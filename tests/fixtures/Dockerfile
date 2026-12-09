# A disposable SSH target. Sessions run as the unprivileged user `dev`, which has
# no administrator rights; the test installs the built Outpost machine service in
# its home. Python runs the fixture coding tools. Native Rust x11rb clipboard needs only xvfb.
FROM ubuntu:22.04
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends openssh-server python3 git ca-certificates xvfb xclip \
    && rm -rf /var/lib/apt/lists/* && mkdir -p /run/sshd \
    && useradd --create-home --shell /bin/bash dev && install -d -m 700 -o dev -g dev /home/dev/.ssh
COPY coding-tool-fixture.py /usr/local/bin/claude
RUN chmod 755 /usr/local/bin/claude && cp /usr/local/bin/claude /usr/local/bin/codex && cp /usr/local/bin/claude /usr/local/bin/kimi && cp /usr/local/bin/claude /usr/local/bin/agy
RUN su dev -c "git init -b main /home/dev/work && git -C /home/dev/work -c user.name=Fixture -c user.email=fixture@example.com commit --allow-empty -m 'Initial commit'"
CMD ["/usr/sbin/sshd", "-D", "-e", "-o", "PermitRootLogin=no", "-o", "PasswordAuthentication=no"]
