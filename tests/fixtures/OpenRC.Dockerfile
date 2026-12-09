# An OpenRC machine without systemd, whose account `dev` has no administrator
# rights: its crontab starts the outbound connection.
# Pure Alpine with NO libstdc++ / libgcc — proves static musl `outpost-terminal` is self-contained.
FROM alpine:3.22
RUN apk add --no-cache openrc busybox-openrc busybox-suid curl ca-certificates bash \
    && rc-update add crond default && adduser -D -s /bin/sh dev
CMD ["sh", "-c", "mkdir -p /run/openrc; touch /run/openrc/softlevel; openrc default; exec sleep infinity"]
