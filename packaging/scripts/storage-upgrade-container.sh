#!/bin/sh
# Brings a Grafeno container's database up to the current storage formats
# (docs/storage-migration.md): stops the container, migrates its /data
# volume with the same image (`grafeno storage apply`), and starts it again,
# whatever happened.
#
#   packaging/scripts/storage-upgrade-container.sh <container> [--yes] [apply options…]
#   packaging/scripts/storage-upgrade-container.sh --compose <service> [--yes] [apply options…]
#
# The settings are /data/grafeno.toml (what the image creates), or the
# container's GRAFENO_CONFIG. Without apply options it runs:
#   --encoding compressed --reindex-existing --fulltext postings
#   --vector-links numbers --verify --compact
# A migration that stops halfway leaves a valid file: run this again with
# `resume` as the only option to finish it.
set -eu

compose=0
if [ "${1:-}" = --compose ]; then
    compose=1
    shift
fi
target=${1:?usage: storage-upgrade-container.sh <container> | --compose <service>}
shift
yes=0
if [ "$#" -gt 0 ] && [ "$1" = --yes ]; then
    yes=1
    shift
fi
if [ "$#" -eq 0 ]; then
    set -- --encoding compressed --reindex-existing --fulltext postings \
        --vector-links numbers --verify --compact
fi
action=apply
if [ "$1" = resume ]; then
    action=resume
    shift
fi

if [ "$compose" = 1 ]; then
    config=/data/grafeno.toml
    run() { docker compose run --rm --no-deps "$target" "$@"; }
    stop() { docker compose stop "$target"; }
    start() { docker compose start "$target"; }
else
    image=$(docker inspect --format '{{.Config.Image}}' "$target")
    config=$(docker inspect --format '{{range .Config.Env}}{{println .}}{{end}}' "$target" \
        | sed -n 's/^GRAFENO_CONFIG=//p')
    config=${config:-/data/grafeno.toml}
    run() { docker run --rm --volumes-from "$target" "$image" "$@"; }
    stop() { docker stop "$target" >/dev/null; }
    start() { docker start "$target" >/dev/null; }
fi

echo "== The plan: grafeno storage $action $*"
stop
status=0
if [ "$action" = apply ]; then
    run storage plan --config "$config" "$@" || status=$?
    if [ "$status" = 0 ] && [ "$yes" != 1 ]; then
        printf 'Migrate %s now (it stays stopped meanwhile)? [y/N] ' "$target"
        read -r answer
        case "$answer" in
            y | Y | yes) ;;
            *) echo "Nothing changed."; start; exit 0 ;;
        esac
    fi
    [ "$status" = 0 ] && { run storage apply --config "$config" "$@" || status=$?; }
else
    run storage resume --config "$config" || status=$?
fi
start
if [ "$status" != 0 ]; then
    echo "The migration stopped (exit $status). The file is valid; run this again" >&2
    echo "with \`resume\` to finish it, or restore the copy it names above." >&2
    exit "$status"
fi
echo "Done; $target is running again."
