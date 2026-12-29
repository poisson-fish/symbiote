#!/bin/sh
# Test an unprivileged worker on an isolated Docker network. The outer
# container has to allow creation of nested namespaces for Bubblewrap.
set -eu
docker build -t symbiote-sandbox-check - < scripts/sandbox.Dockerfile
docker run --rm --init --network none --cap-drop ALL --security-opt seccomp=unconfined \
  ${SYMBIOTE_CI_APPARMOR:+--security-opt=apparmor=symbiote-ci} \
  -v "$PWD/scripts/check-provider.py:/check-provider.py:ro" \
  -v "$PWD/${1:-target/debug/symbioted}:/symbioted:ro" symbiote-sandbox-check
