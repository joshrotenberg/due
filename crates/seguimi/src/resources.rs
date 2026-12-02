use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    convert::Infallible,
    hash::{Hash, Hasher},
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    task::{Context, Poll},
    time::Duration,
};

use serde_json::{Value, json};
use tower::Service as TowerService;
use tower_mcp::{
    JsonRpcError, McpRouter, NotificationSender, ResourceTemplateBuilder, RouterRequest,
    RouterResponse, ServerNotification,
    protocol::{EmptyResult, McpRequest, McpResponse, ReadResourceResult, ResourceDefinition},
};
use uuid::Uuid;

use super::{App, follower_document};
use crate::{Result, findings::Id, state::Definition};

const MIME: &str = "application/json";
const MAX_SUBSCRIPTIONS: usize = 256;

#[derive(Clone, Copy)]
pub(super) enum Uri {
    Finding(Id),
    Follower(Uuid),
    Index(Uuid),
}

impl std::str::FromStr for Uri {
    type Err = &'static str;

    fn from_str(uri: &str) -> std::result::Result<Self, Self::Err> {
        if let Some(id) = uri.strip_prefix("seguimi://findings/") {
            return Ok(Self::Finding(id.parse()?));
        }
        let invalid = "invalid seguimi resource URI";
        let path = uri.strip_prefix("seguimi://followers/").ok_or(invalid)?;
        let (id, index) = path
            .strip_suffix("/findings")
            .map_or((path, false), |id| (id, true));
        let follower: Uuid = id.parse().map_err(|_| invalid)?;
        if id != follower.to_string() {
            return Err(invalid);
        }
        Ok(if index {
            Self::Index(follower)
        } else {
            Self::Follower(follower)
        })
    }
}

impl Uri {
    fn follower(self) -> Uuid {
        match self {
            Self::Finding(id) => id.follower,
            Self::Follower(id) | Self::Index(id) => id,
        }
    }

    fn uri(self) -> String {
        match self {
            Self::Finding(id) => id.uri(),
            Self::Follower(id) => format!("seguimi://followers/{id}"),
            Self::Index(id) => format!("seguimi://followers/{id}/findings"),
        }
    }

    fn document(self, app: &App, definition: &Definition) -> Option<Value> {
        match self {
            Self::Finding(id) => definition
                .findings
                .get(id.index)
                .map(|record| record.document(id, &definition.target.key)),
            Self::Follower(id) => {
                let live = app.live.lock().unwrap();
                Some(follower_document(definition, live.followers.get(&id)))
            }
            Self::Index(id) => {
                let entries: Vec<_> = definition.findings.iter().enumerate().map(|(index, record)| {
                    let id = definition.finding_id(index);
                    json!({
                        "id": id.to_string(), "severity": record.finding.severity,
                        "status": record.status(), "title": record.finding.title, "uri": id.uri(),
                    })
                }).collect();
                Some(json!({"follower": id, "findings": entries}))
            }
        }
    }
}

pub(super) fn templates(mut router: McpRouter, app: &Arc<App>) -> McpRouter {
    for (name, pattern) in [
        ("Finding", "seguimi://findings/{id}"),
        ("Follower", "seguimi://followers/{follower_id}"),
        (
            "Findings index",
            "seguimi://followers/{follower_id}/findings",
        ),
    ] {
        let app = app.clone();
        let template = ResourceTemplateBuilder::new(pattern)
            .name(name)
            .mime_type(MIME)
            .handler(move |uri, _| {
                let app = app.clone();
                async move {
                    let missing =
                        || tower_mcp::Error::JsonRpc(JsonRpcError::resource_not_found(&uri));
                    let key = uri.parse().map_err(|_| missing())?;
                    let document = app
                        .resource_document(key)
                        .map_err(|error| tower_mcp::Error::JsonRpc(internal(&error)))?
                        .ok_or_else(missing)?;
                    Ok(ReadResourceResult::text_with_mime(
                        uri,
                        document.to_string(),
                        MIME,
                    ))
                }
            });
        router = router.resource_template(template);
    }
    router
}

#[derive(Default)]
pub(super) struct Subscriptions {
    sender: OnceLock<NotificationSender>,
    entries: Mutex<HashMap<String, Subscription>>,
}

struct Subscription {
    uri: Uri,
    snapshot: Option<u64>,
}

fn snapshot(document: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    document.hash(&mut hasher);
    hasher.finish()
}

impl App {
    pub(super) fn resource_document(&self, uri: Uri) -> Result<Option<Value>> {
        Ok(self
            .visible_definition(uri.follower())?
            .and_then(|definition| uri.document(self, &definition)))
    }

    fn listed_resources(&self) -> Vec<ResourceDefinition> {
        let live = self.live.lock().unwrap();
        let mut ids: Vec<_> = live
            .followers
            .iter()
            .filter(|(_, worker)| worker.active())
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.into_iter()
            .flat_map(|id| {
                [
                    (Uri::Follower(id), "Follower"),
                    (Uri::Index(id), "Findings index"),
                ]
                .map(|(uri, name)| ResourceDefinition {
                    uri: uri.uri(),
                    name: format!("{name} {id}"),
                    title: None,
                    description: None,
                    mime_type: Some(MIME.into()),
                    icons: None,
                    size: None,
                    annotations: None,
                    meta: None,
                })
            })
            .collect()
    }

    fn change_subscription(
        &self,
        uri: &str,
        subscribe: bool,
    ) -> std::result::Result<(), JsonRpcError> {
        let missing = || JsonRpcError::resource_not_found(uri);
        let key: Uri = uri.parse().map_err(|_| missing())?;
        let mut entries = self.resources.entries.lock().unwrap();
        if !subscribe && entries.remove(uri).is_some() {
            return Ok(());
        }
        let document = self
            .resource_document(key)
            .map_err(|error| internal(&error))?
            .ok_or_else(missing)?;
        if subscribe && !entries.contains_key(uri) {
            if entries.len() >= MAX_SUBSCRIPTIONS {
                return Err(JsonRpcError::invalid_params(
                    "seguimi resource subscription limit reached",
                ));
            }
            entries.insert(
                uri.to_owned(),
                Subscription {
                    uri: key,
                    snapshot: Some(snapshot(&document)),
                },
            );
        }
        Ok(())
    }

    pub(super) fn refresh_subscriptions(&self) {
        let Some(sender) = self.resources.sender.get() else {
            return;
        };
        let mut entries = self.resources.entries.lock().unwrap();
        let mut definitions = HashMap::new();
        for (uri, entry) in &mut *entries {
            let definition = definitions
                .entry(entry.uri.follower())
                .or_insert_with(|| self.visible_definition(entry.uri.follower()));
            let Ok(definition) = definition else {
                continue;
            };
            let current = definition
                .as_ref()
                .and_then(|definition| entry.uri.document(self, definition))
                .as_ref()
                .map(snapshot);
            if current != entry.snapshot
                && sender
                    .try_send(ServerNotification::ResourceUpdated { uri: uri.clone() })
                    .is_ok()
            {
                entry.snapshot = current;
            }
        }
    }

    pub(super) async fn watch_subscriptions(&self) {
        // In-process commits wake this loop. Hooks are separate processes and
        // publish their changes through the same atomic files.
        let mut timer = tokio::time::interval(Duration::from_millis(200));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = timer.tick() => {},
                () = self.store.changed() => {},
            }
            self.refresh_subscriptions();
        }
    }
}

fn internal(error: &crate::Error) -> JsonRpcError {
    JsonRpcError::internal_error(crate::findings::bounded_redaction(&error.to_string(), 1024))
}

#[derive(Clone)]
pub(super) struct Service {
    router: McpRouter,
    app: Arc<App>,
}

impl Service {
    pub(super) fn new(router: McpRouter, app: Arc<App>) -> Self {
        if let Some(sender) = router.notification_sender() {
            let _ = app.resources.sender.set(sender.clone());
        }
        Self { router, app }
    }
}

enum Request {
    List,
    Subscribe(String),
    Unsubscribe(String),
}

impl TowerService<RouterRequest> for Service {
    type Response = RouterResponse;
    type Error = Infallible;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<std::result::Result<(), Self::Error>> {
        self.router.poll_ready(cx)
    }

    fn call(&mut self, request: RouterRequest) -> Self::Future {
        let operation = match &request.inner {
            McpRequest::ListResources(_) => Request::List,
            McpRequest::SubscribeResource(params) => Request::Subscribe(params.uri.clone()),
            McpRequest::UnsubscribeResource(params) => Request::Unsubscribe(params.uri.clone()),
            _ => return self.router.call(request),
        };
        let response = self.router.call(request);
        let app = self.app.clone();
        Box::pin(async move {
            let mut response = response.await?;
            match operation {
                Request::List => {
                    // The router validates the request and produces the empty
                    // page. At most two resources per live follower fit on it.
                    if let Ok(McpResponse::ListResources(page)) = &mut response.inner {
                        page.resources = app.listed_resources();
                    }
                }
                Request::Subscribe(ref uri) | Request::Unsubscribe(ref uri) => {
                    // Tower-mcp 0.30 only accepts static resources here. Keep
                    // its lifecycle and protocol checks, then handle runtime
                    // URIs after its static lookup returns resource not found.
                    let missing = JsonRpcError::resource_not_found(uri);
                    if response.inner.as_ref().is_err_and(|error| {
                        error.code == missing.code && error.data == missing.data
                    }) {
                        let subscribe = matches!(operation, Request::Subscribe(_));
                        response.inner = app.change_subscription(uri, subscribe).map(|()| {
                            if subscribe {
                                McpResponse::SubscribeResource(EmptyResult {})
                            } else {
                                McpResponse::UnsubscribeResource(EmptyResult {})
                            }
                        });
                    }
                }
            }
            Ok(response)
        })
    }
}
