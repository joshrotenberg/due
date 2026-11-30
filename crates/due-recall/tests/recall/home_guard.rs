use std::{fs, process::Command};

use due_recall::{
    Paths,
    index::{Index, IndexError, SearchOpts},
    sessions::{self, Error},
};

use crate::common::Fixture;

#[test]
fn library_protects_the_legacy_index() {
    const CHILD: &str = "DUE_TEST_RECALL_HOME_GUARD_CHILD";
    if std::env::var_os(CHILD).is_some() {
        check_library_in_child();
        return;
    }
    let f = Fixture::new();
    let legacy = f.dir.path().join(".trovador");
    let before = b"existing trovador index";
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("index.db"), before).unwrap();

    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "home_guard::library_protects_the_legacy_index"])
        .env(CHILD, "1")
        .env("HOME", f.dir.path())
        .env("DUE_RECALL_HOME", &legacy)
        .env("TROVADOR_HOME", &legacy)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(legacy.join("index.db")).unwrap(), before);
    assert_eq!(fs::read_dir(legacy).unwrap().count(), 1);
}

fn check_library_in_child() {
    let mut ctx = Fixture::new().ctx();
    ctx.paths.home = Paths::from_env().home;
    let home = &ctx.paths.home;
    for result in [
        Index::open(&ctx.paths, &ctx.limits).map(|_| ()),
        Index::open_existing(&ctx.paths, &ctx.limits).map(|_| ()),
        Index::open_read_only(&ctx.paths, &ctx.limits).map(|_| ()),
    ] {
        assert!(
            matches!(result, Err(IndexError::HomeConflict(_))),
            "{result:?}"
        );
        assert_eq!(
            fs::read(home.join("index.db")).unwrap(),
            b"existing trovador index"
        );
    }
    let result = sessions::reindex(&ctx, true);
    assert!(
        matches!(result, Err(Error::Index(IndexError::HomeConflict(_)))),
        "{result:?}"
    );
    assert_eq!(
        fs::read(home.join("index.db")).unwrap(),
        b"existing trovador index"
    );
    let result = sessions::search(
        &ctx,
        &SearchOpts {
            query: "needle".into(),
            ..SearchOpts::default()
        },
    );
    assert!(
        matches!(result, Err(Error::Index(IndexError::HomeConflict(_)))),
        "{result:?}"
    );
    assert_eq!(
        fs::read(home.join("index.db")).unwrap(),
        b"existing trovador index"
    );

    #[cfg(feature = "mcp")]
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let mut client =
                tower_mcp::TestClient::from_router(due_recall::mcp::router(ctx.clone()));
            client.initialize().await;
            let response = client
                .call_tool("search", serde_json::json!({"query":"needle"}))
                .await;
            assert!(response.is_error);
            assert!(
                response
                    .all_text()
                    .contains("due recall keeps its own index")
            );
            assert_eq!(
                fs::read(home.join("index.db")).unwrap(),
                b"existing trovador index"
            );
        });
}
