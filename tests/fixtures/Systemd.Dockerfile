# A systemd machine whose account `dev` has no administrator rights but may, as on
# most systems, keep its own services running while logged out. Tests log in over
# SSH on port 2222, which starts its systemd user manager.
FROM ubuntu:22.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
      systemd systemd-sysv dbus libpam-systemd policykit-1 openssh-server curl ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --shell /bin/bash dev && install -d -m 700 -o dev -g dev /home/dev/.ssh \
    && printf 'Port 2222\nPasswordAuthentication no\nPermitRootLogin no\n' > /etc/ssh/sshd_config.d/test.conf \
    && systemctl enable ssh
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
