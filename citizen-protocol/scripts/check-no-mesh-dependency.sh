#!/usr/bin/env bash
# Guards the optional-mesh invariant: the protocol stack must run, build, and
# be tested without the citizen-mesh overlay. Nothing in citizen-protocol may
# name a mesh dependency; the only allowed edge points the other way, from
# citizen-mesh/Cargo.toml to crates/pqsign.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
status=0
checked=0

while IFS= read -r manifest; do
    checked=$((checked + 1))
    hits="$(grep -nE '^[[:space:]]*(mesh|mesh[-_a-zA-Z0-9.]*|citizen-mesh[-_a-zA-Z0-9.]*)[[:space:]]*=' "$manifest" || true)"
    paths="$(grep -nE 'path[[:space:]]*=[[:space:]]*"[^"]*citizen-mesh' "$manifest" || true)"
    if [ -n "$hits" ] || [ -n "$paths" ]; then
        printf 'error: %s depends on the optional mesh workspace:\n' "$manifest" >&2
        printf '%s\n%s\n' "$hits" "$paths" | grep -v '^$' >&2 || true
        echo 'error: mesh connectivity is an optional layer; the node, ledger, governance, wallet, and API stacks must build and run without it.' >&2
        status=1
    fi
done < <(find "$root" -type f -name Cargo.toml -not -path '*/target/*' | sort)

if [ "$status" -ne 0 ]; then
    exit 1
fi

echo "mesh stays optional: $checked manifests in citizen-protocol, none depends on citizen-mesh"
