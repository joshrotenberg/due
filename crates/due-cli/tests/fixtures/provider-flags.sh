#!/bin/sh
# Advertise native options without accepting a provider invocation.
set -eu

provider=${0##*/}
# Each check gives the fixture its own HOME and should ask for each command once.
seen="$HOME/.seen-$*"
if [ -e "$seen" ]; then
    printf 'Duplicate fixture invocation\n' >&2
    exit 1
fi
: > "$seen"

case "$provider:$*" in
    'claude:--version'|'codex:--version')
        printf 'fake %s 1.0\n' "$provider"
        ;;
    'claude:--help')
        /bin/cat <<'EOF'
Options:
  -p, --print  Print the response
  --output-format <FORMAT>
  --verbose
  --model <MODEL>
  --effort <LEVEL>
  --json-schema <SCHEMA>
  -r, --resume <SESSION>
  --no-session-persistence
  --permission-mode <MODE>
  --permission-prompts <MODE>
  --strict-mcp-config
  --mcp-config <CONFIG>
  --setting-sources <SOURCES>
  --settings <SETTINGS>
  --disable-slash-commands
  --no-chrome
  --name <NAME>
  --tools <TOOLS>
  --allowedTools <TOOLS>
  --disallowedTools <TOOLS>
EOF
        ;;
    'codex:exec --help'|'codex:exec resume --help')
        /bin/cat <<'EOF'
Options:
  -m, --model <MODEL>
  --json
  -o, --output-last-message <FILE>
  --disable <FEATURE>
  --ignore-user-config
  --ignore-rules
  --skip-git-repo-check
EOF
        if [ "$*" = 'exec --help' ]; then
            printf '%s\n' '  --output-schema <FILE>' '  --ephemeral'
        else
            /bin/cat <<'EOF'
  --output-schema=<FILE>
EOF
        fi
        ;;
    *)
        printf 'Unexpected fixture invocation\n' >&2
        exit 1
        ;;
esac
