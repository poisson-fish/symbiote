#!/bin/sh
# Run only against a disposable, network-disabled gateway and test origin.
set -eu
docker build -t symbiote-shared-check - < scripts/shared.Dockerfile
docker build -t symbiote-web-check - < scripts/web.Dockerfile
bin=${1:-target/debug}
docker run --rm --init --network none --add-host symbiote.test:100.64.0.42 --cap-add NET_ADMIN --security-opt seccomp=unconfined \
  ${SYMBIOTE_CI_APPARMOR:+--security-opt=apparmor=symbiote-ci} \
  -e SYMBIOTE_WEB=1 -e SYMBIOTE_TEST_UIDS=1 -e PYTHONDONTWRITEBYTECODE=1 \
  -v "$PWD/scripts:/checks:ro" \
  -v "$PWD/$bin/symbiote:/bin-test/symbiote:ro" \
  -v "$PWD/$bin/symbioted:/bin-test/symbioted:ro" \
  symbiote-web-check sh -ec '
    ip link add test0 type dummy
    ip addr add 100.64.0.42/32 dev test0
    ip link set test0 up
    ip route add default dev test0
    mkdir -p /mnt/c/Windows/System32 /run/WSL /usr/lib/wsl
    touch /mnt/c/Windows/System32/cmd.exe /init
    exec /check/bin/python /checks/check-shared.py /bin-test/symbioted 100.64.0.42
  '
