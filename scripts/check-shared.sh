#!/bin/sh
# Give only the disposable namespace a synthetic tailnet address. The
# harness starts the gateway and workers as distinct unprivileged users.
set -eu
docker build -t symbiote-shared-check - < scripts/shared.Dockerfile
bin=${1:-target/debug}
docker run --rm --init --network none --cap-add NET_ADMIN --security-opt seccomp=unconfined \
  ${SYMBIOTE_CI_APPARMOR:+--security-opt=apparmor=symbiote-ci} \
  -e SYMBIOTE_REQUIRE_SANDBOX=1 -e SYMBIOTE_TEST_UIDS=1 -e SYMBIOTE_TEST_PROVIDER \
  -v "$PWD/scripts/check-setup.py:/checks/check-setup.py:ro" \
  -v "$PWD/scripts/check-shared.py:/checks/check-shared.py:ro" \
  -v "$PWD/scripts/gateway-state.py:/checks/gateway-state.py:ro" \
  -v "$PWD/scripts/check_phase7.py:/checks/check_phase7.py:ro" \
  -v "$PWD/scripts/terminal_screen.py:/checks/terminal_screen.py:ro" \
  -v "$PWD/scripts/check_phase8.py:/checks/check_phase8.py:ro" \
  -v "$PWD/scripts/phase7_rehearsal.py:/checks/phase7_rehearsal.py:ro" \
  -v "$PWD/scripts/check_phase6.py:/checks/check_phase6.py:ro" \
  -v "$PWD/$bin/symbiote:/bin-test/symbiote:ro" \
  -v "$PWD/$bin/symbioted:/bin-test/symbioted:ro" \
  symbiote-shared-check sh -ec '
    ip addr add 192.168.10.3/32 dev lo
    SYMBIOTE_TEST_LAN=192.168.10.3 python3 /checks/check-setup.py /bin-test/symbioted
    ip addr del 192.168.10.3/32 dev lo
    ip addr add 100.64.0.42/32 dev lo
    exec python3 /checks/check-shared.py /bin-test/symbioted 100.64.0.42
  '
