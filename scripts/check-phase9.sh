#!/bin/sh
# Linux, from the repository root. Use the combined remote-provider build.
set -eu
bin=${1:-target/debug}
set --
if [ "${SYMBIOTE_TEST_SPLIT:-0}" = 1 ]; then
    set -- -v "$PWD/$bin/worker:/bin-test/worker:ro" -v "$PWD/$bin/provider:/bin-test/provider:ro"
fi
docker build -t symbiote-shared-check - < scripts/shared.Dockerfile
docker run --rm --init --network none --cap-add NET_ADMIN \
    "$@" -e SYMBIOTE_TEST_SPLIT -e SYMBIOTE_RELAY_SAMPLE_SECONDS \
    -e SYMBIOTE_TEST_PRESENCE_SECONDS \
    -e SYMBIOTE_TEST_UIDS=1 -e PYTHONDONTWRITEBYTECODE=1 \
    -v "$PWD/scripts:/checks:ro" -v "$PWD/demo:/demo:ro" \
    -v "$PWD/$bin/symbioted:/bin-test/symbioted:ro" \
    -v "$PWD/$bin/symbiote:/bin-test/symbiote:ro" \
    symbiote-shared-check sh -ec '
        ip addr add 100.64.0.42/32 dev lo
        python3 /checks/test_relay_traffic.py
        exec python3 /checks/check_phase9.py /bin-test/symbioted 100.64.0.42
    '
