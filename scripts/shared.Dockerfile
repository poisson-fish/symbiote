FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    python3 python3-cryptography python3-cbor2 bubblewrap util-linux iproute2 \
    && rm -rf /var/lib/apt/lists/*
