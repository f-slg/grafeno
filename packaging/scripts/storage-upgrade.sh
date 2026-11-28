#!/bin/sh
# Brings a Grafeno service's database up to the current storage formats
# (docs/storage-migration.md): plans the migration, stops the service,
# backs the file up and migrates it (`grafeno storage apply`), and starts
# the service again, whatever happened.
#
#   sudo packaging/scripts/storage-upgrade.sh [instance] [--yes] [apply options…]
#
# The instance is `grafeno` (the `grafeno` unit, /etc/grafeno/grafeno.toml)
# by default, or a name (`grafeno@NAME`, /etc/grafeno/NAME.toml). Without
# apply options it runs:
#   --encoding compressed --reindex-existing --fulltext postings
#   --vector-links numbers --verify --compact
# A migration that stops halfway leaves a valid file: `grafeno storage
# resume --config …` runs it to its end. The file as it was is kept beside
# it as <file>.before-<id>.redb.
set -eu

instance=grafeno
yes=0
if [ "$#" -gt 0 ] && [ "${1#-}" = "$1" ]; then
    instance=$1
    shift
fi
if [ "$#" -gt 0 ] && [ "$1" = --yes ]; then
    yes=1
    shift
fi
if [ "$#" -eq 0 ]; then
    set -- --encoding compressed --reindex-existing --fulltext postings \
        --vector-links numbers --verify --compact
fi

if [ "$instance" = grafeno ]; then
    unit=grafeno.service
    config=/etc/grafeno/grafeno.toml
else
    unit="grafeno@$instance.service"
    config="/etc/grafeno/$instance.toml"
fi
[ -f "$config" ] || { echo "no settings at $config" >&2; exit 1; }
command -v grafeno >/dev/null || { echo "grafeno is not on the PATH" >&2; exit 1; }

echo "== The file now"
grafeno storage status --config "$config"
echo
echo "== The plan: grafeno storage apply $*"
grafeno storage plan --config "$config" "$@"
echo
if [ "$yes" != 1 ]; then
    printf 'Stop %s and migrate? [y/N] ' "$unit"
    read -r answer
    case "$answer" in
        y | Y | yes) ;;
        *) echo "Nothing changed."; exit 0 ;;
    esac
fi

running=0
if systemctl is-active --quiet "$unit"; then
    running=1
    systemctl stop "$unit"
fi
status=0
# The service runs as the `grafeno` user: the migration does too, so the
# files it writes keep their owner.
if id grafeno >/dev/null 2>&1 && [ "$(id -u)" = 0 ]; then
    runuser -u grafeno -- grafeno storage apply --config "$config" "$@" || status=$?
else
    grafeno storage apply --config "$config" "$@" || status=$?
fi
if [ "$running" = 1 ]; then
    systemctl start "$unit"
fi
if [ "$status" != 0 ]; then
    echo "The migration stopped (exit $status). The file is valid; run" >&2
    echo "  grafeno storage resume --config $config" >&2
    echo "with the service stopped to finish it, or restore the copy it names above." >&2
    exit "$status"
fi
echo "Done; $unit is $( [ "$running" = 1 ] && echo running again || echo stopped, as it was )."
