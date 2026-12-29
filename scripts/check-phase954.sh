#!/bin/sh
# A full run uses one relay, 100 gateways and 86,400 real seconds after enrollment.
set -eu
bin=${1:-target/debug}
docker build -t symbiote-shared-check - < scripts/shared.Dockerfile >&2
set --
if [ -n "${SYMBIOTE_SOAK_REPORT:-}" ]; then
    # Bind only a fresh report, never the directory containing prior runs.
    report=$(cd "$(dirname "$SYMBIOTE_SOAK_REPORT")" && pwd)/$(basename "$SYMBIOTE_SOAK_REPORT")
    (umask 077; set -C; : > "$report")
    set -- --detach --mount "type=bind,source=$report,target=/report.jsonl"
fi
docker run --rm --init --network none --cap-add NET_ADMIN "$@" \
    -e SYMBIOTE_SOAK_GATEWAYS -e SYMBIOTE_SOAK_SECONDS -e SYMBIOTE_TEST_PRESENCE_SECONDS \
    -e SYMBIOTE_TEST_UIDS=1 -e PYTHONDONTWRITEBYTECODE=1 \
    -v "$PWD/scripts:/checks:ro" \
    -v "$PWD/$bin/symbioted:/bin-test/symbioted:ro" \
    symbiote-shared-check sh -ec '
        if [ -f /report.jsonl ]; then exec >>/report.jsonl; fi
        ip addr add 100.64.0.42/32 dev lo
        python3 /checks/test_relay_traffic.py >&2
        exec python3 /checks/check_phase954.py /bin-test/symbioted 100.64.0.42
    '
