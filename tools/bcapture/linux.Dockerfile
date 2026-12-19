FROM debian:stable-slim@sha256:a64d9dbf633e2a2503afac76be521dc25d9b5765150b30d31a3914d4ae969cab
RUN apt-get update && apt-get install -y --no-install-recommends \
    coreutils grep sed gawk diffutils findutils bc procps psmisc util-linux util-linux-extra \
    lsof time pciutils usbutils adjtimex ncurses-bin tree openssh-client openssl rustc \
    less ed vim man-db groff-base kbd xterm fbset bsdextrautils \
    gzip bzip2 xz-utils tar cpio binutils sharutils unzip zip ncompress lzip \
    && dpkg-query -W -f='${Package}\t${Version}\n' less ed vim man-db groff-base kbd xterm fbset \
        gzip bzip2 xz-utils tar cpio binutils sharutils unzip zip ncompress lzip \
        > /usr/share/bcapture-versions \
    && test -x /usr/sbin/hwclock && test -x /usr/bin/ssh && test -x /usr/bin/openssl \
    && rm -rf /var/lib/apt/lists/*
