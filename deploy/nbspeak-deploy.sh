#!/bin/sh
# 服务端镜像部署（root 运行；CI 调用：/usr/local/bin/nbspeak-deploy /tmp/nbspeak-server.tar）
set -eu

TARBALL="${1:-/tmp/nbspeak-server.tar}"

if [ ! -f "$TARBALL" ]; then
    echo "找不到镜像包: $TARBALL" >&2
    exit 1
fi

podman load -i "$TARBALL"
rm -f "$TARBALL"
systemctl daemon-reload
systemctl restart nbspeak-server
echo "nbspeak-server 镜像已加载并重启"
