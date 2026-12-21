# Debian no longer ships a standalone sysklogd klogd.
FROM alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc AS kernel-log
RUN apk add --no-cache sysklogd=1.5.1-r5 && cp "/$(apk info -L sysklogd | grep /klogd$)" /klogd

# The current distribution retired the classic wtmp and lastlog readers.
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS records
RUN apt-get update && apt-get install -y --no-install-recommends util-linux login passwd bsdextrautils \
    && apt-get download sysvinit-core && dpkg-deb -x sysvinit-core_*.deb /init-tools \
    && mkdir /records \
    && cp /usr/bin/faillog /usr/sbin/groupmems /records/ \
    && dpkg-query -W -f='${Package} ${Version}\n' passwd > /records/shadow-version \
    && cp /usr/bin/last /usr/bin/lastb /usr/bin/lastlog /usr/bin/mesg /usr/bin/utmpdump /records/ \
    && cp /usr/bin/write /init-tools/sbin/runlevel /init-tools/sbin/init /init-tools/sbin/shutdown /init-tools/sbin/halt /init-tools/sbin/reboot /init-tools/sbin/poweroff /records/ \
    && dpkg-query -W -f='${Package} ${Version}\n' util-linux login bsdextrautils > /records/versions \
    && printf 'sysvinit-core %s\n' "$(dpkg-deb -f sysvinit-core_*.deb Version)" >> /records/versions

FROM debian:stable-slim@sha256:a64d9dbf633e2a2503afac76be521dc25d9b5765150b30d31a3914d4ae969cab
COPY --from=records /records /opt/records
COPY --from=kernel-log /klogd /opt/records/klogd
RUN apt-get update && apt-get install -y --no-install-recommends \
    debianutils dpkg sysvinit-utils watchdog cron inetutils-syslogd musl whois passwd adduser login \
    coreutils grep sed gawk diffutils findutils bc dc procps psmisc sysstat hexedit beep util-linux util-linux-extra uuid-runtime \
    lsof time pciutils usbutils adjtimex ncurses-bin tree openssh-client openssl rustc \
    iproute2 net-tools ifupdown hostname netcat-openbsd bind9-dnsutils bind9-host rdate tftp-hpa inetutils-telnet inetutils-ftp sendmail-bin \
    inetutils-inetd inetutils-ftpd inetutils-telnetd tftpd-hpa \
    inetutils-ping inetutils-traceroute iputils-tracepath iputils-clockdiff wget curl ntpsec \
    logrotate anacron m4 \
    moreutils pv locate ipcalc-ng fdisk dosfstools e2fsprogs mount parted \
    less ed vim nano man-db groff-base kbd xterm fbset bsdextrautils \
    gzip bzip2 xz-utils tar cpio binutils sharutils unzip zip zstd ncompress lzip lzop file gettext-base \
    && dpkg-query -W -f='${Package}\t${Version}\n' less ed vim nano man-db groff-base kbd xterm fbset \
        gzip bzip2 xz-utils tar cpio binutils sharutils unzip zip zstd ncompress lzip lzop file gettext-base \
        > /usr/share/bcapture-versions \
    && ln -sf inetutils-inetd /usr/sbin/inetd \
    && test -x /usr/sbin/hwclock && test -x /usr/bin/ssh && test -x /usr/bin/openssl \
    && rm -rf /var/lib/apt/lists/*

# The catalog cases of gettext and ngettext need a locale that is not C. The
# fixture's catalog was built with msgfmt.
RUN apt-get update && apt-get install -y --no-install-recommends gettext locales \
    && dpkg-query -W -f='${Package}\t${Version}\n' gettext locales >> /usr/share/bcapture-versions \
    && localedef -i fr_FR -f UTF-8 fr_FR.UTF-8 \
    && rm -rf /var/lib/apt/lists/*

# Linux extended attribute commands for the userland suites.
RUN apt-get update && apt-get install -y --no-install-recommends attr \
    && rm -rf /var/lib/apt/lists/*

# Disk maintenance tools and the stream relay.
RUN apt-get update && apt-get install -y --no-install-recommends logsave socat \
    && rm -rf /var/lib/apt/lists/*

# The privilege commands: sudo and visudo, and the console lock.
RUN apt-get update && apt-get install -y --no-install-recommends sudo vlock \
    && dpkg-query -W -f='${Package}\t${Version}\n' sudo vlock >> /usr/share/bcapture-versions \
    && rm -rf /var/lib/apt/lists/*

# The SSH server, for sshd's option and configuration checks (-t). Its own
# package scripts would generate host keys; the suites supply their own.
RUN apt-get update && apt-get install -y --no-install-recommends openssh-server \
    && dpkg-query -W -f='${Package}\t${Version}\n' openssh-server >> /usr/share/bcapture-versions \
    && rm -f /etc/ssh/ssh_host_* \
    && rm -rf /var/lib/apt/lists/*
