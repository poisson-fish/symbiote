FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends python3 bubblewrap util-linux \
    && rm -rf /var/lib/apt/lists/*
USER 1000:1000
ENV SYMBIOTE_REQUIRE_SANDBOX=1 SYMBIOTE_SANDBOX_DIAGNOSTICS=1
CMD ["python3", "/check-provider.py", "/symbioted", "TestProvider.test_linux_runner", "-v"]
