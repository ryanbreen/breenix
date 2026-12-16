FROM fedora:43
RUN dnf -y install util-linux-core util-linux && dnf clean all
