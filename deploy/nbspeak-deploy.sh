#!/bin/sh
# 服务端部署脚本（在目标服务器上以 root 运行）。
# GitHub Actions 的 deploy-server 任务通过 `sudo -n /usr/local/bin/nbspeak-deploy /tmp/nbspeak-server.tar.gz` 调用。
#
# 首次部署前在服务器上执行（见 README「发布与部署」）：
#   sudo install -m 755 deploy/nbspeak-deploy.sh /usr/local/bin/nbspeak-deploy
set -eu

TARBALL="${1:-/tmp/nbspeak-server.tar.gz}"

if [ ! -f "$TARBALL" ]; then
    echo "找不到部署包: $TARBALL" >&2
    exit 1
fi

mkdir -p /opt/nbspeak
rm -f /opt/nbspeak/nbspeak-server
tar -xzf "$TARBALL" -C /opt/nbspeak
chown -R nbspeak:nbspeak /opt/nbspeak 2>/dev/null || true
install -m 644 /opt/nbspeak/nbspeak-server.service /etc/systemd/system/nbspeak-server.service
systemctl daemon-reload
systemctl enable nbspeak-server >/dev/null 2>&1 || true
systemctl restart nbspeak-server
rm -f "$TARBALL"
echo "nbspeak-server 已更新并重启"
