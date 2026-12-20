# Build from a local tag of the selected immutable bcapture oracle.
ARG ORACLE=breenix-bcapture-linux:lane-1f-20261217
FROM ${ORACLE}
RUN apt-get update && apt-get install -y --no-install-recommends strace linux-perf \
    && rm -rf /var/lib/apt/lists/*
LABEL speedbench.diagnostic=true
