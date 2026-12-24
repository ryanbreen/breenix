# The bcapture reference image and the one tool demo-patch needs beyond it.
ARG BASE=breenix-bcapture-linux
FROM ${BASE}
RUN apt-get update && apt-get install -y --no-install-recommends patch \
    && rm -rf /var/lib/apt/lists/*
