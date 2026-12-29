#!/bin/sh
# Run from the repository root on Linux. An optional GGUF must already
# be available locally. No inference endpoint is published on the host.
set -eu
bin=$(mktemp -d)
llama=
cleanup_phase7() {
    if [ -n "$llama" ]; then docker stop -t 2 "$llama" >/dev/null || true; fi
    rm -rf "$bin"
}
trap cleanup_phase7 EXIT
build=${CARGO_TARGET_DIR:-target}/debug
cargo build --locked -p symbiote
cp "$build/symbiote" "$bin/"
for role in gateway remote-provider remote-worker; do
    cargo build --locked -p symbioted --no-default-features --features "$role"
    cp "$build/symbioted" "$bin/${role#remote-}"
done
mv "$bin/gateway" "$bin/symbioted"
# Leave the combined binary available for the other shared checks.
cargo build --locked -p symbioted --features remote-provider
docker build -t symbiote-shared-check - < scripts/shared.Dockerfile
network=none
live=0
if [ -n "${SYMBIOTE_PHASE7_GGUF:-}" ]; then
    test -f "$SYMBIOTE_PHASE7_GGUF"
    llama=$(docker run --pull never --rm -d --network none --cap-drop ALL \
        --user 1003:1003 -v "$SYMBIOTE_PHASE7_GGUF:/model.gguf:ro" \
        ghcr.io/ggml-org/llama.cpp:server --model /model.gguf --alias phase7 \
        --host 127.0.0.1 --port 8080 -c 4096 --parallel 1 --jinja --no-webui --temp 0)
    network="container:$llama"
    live=1
    docker run --rm --network "$network" symbiote-shared-check python3 -c '
import time, urllib.request
for _ in range(120):
    try:
        with urllib.request.urlopen("http://127.0.0.1:8080/health", timeout=1) as r:
            if r.status == 200: break
    except OSError: time.sleep(.5)
else: raise SystemExit("local model failed to start")
'
fi
# The test processes drop privileges. Only the enclosing network namespace
# needs NET_ADMIN for the synthetic tailnet address.
chmod 755 "$bin"
docker run --rm --init --network "$network" --cap-add NET_ADMIN --security-opt seccomp=unconfined \
    -e SYMBIOTE_TEST_SPLIT=1 -e SYMBIOTE_TEST_UIDS=1 -e SYMBIOTE_TEST_PROVIDER=1 \
    -e SYMBIOTE_TEST_LLAMA="$live" -e PYTHONDONTWRITEBYTECODE=1 \
    -v "$PWD/scripts:/checks:ro" -v "$bin:/bin-test:ro" \
    symbiote-shared-check sh -ec '
        ip addr add 100.64.0.42/32 dev lo
        exec python3 /checks/check-shared.py /bin-test/symbioted 100.64.0.42
    '
# Reuse these exact binaries for Phase 8 before the temporary build is removed.
python3 scripts/phase8_devices.py "$bin" "$build/symbioted"
