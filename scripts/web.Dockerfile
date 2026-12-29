FROM symbiote-shared-check
RUN apt-get update && apt-get install -y --no-install-recommends chromium python3-venv fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/* \
    && python3 -m venv --system-site-packages /check \
    && /check/bin/pip install --no-cache-dir playwright==1.66.1
RUN /check/bin/playwright install --with-deps webkit
RUN apt-get update && apt-get install -y --no-install-recommends libnss3-tools && rm -rf /var/lib/apt/lists/*
