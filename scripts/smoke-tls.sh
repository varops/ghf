#!/usr/bin/env bash
# Smoke-test built binaries: start ghf-server with TLS and have the client
# trust it over the default (post-quantum) key exchange. Catches a server
# binary that cannot start TLS, as happened with 0.1.0-rc.4.
#
# Usage: scripts/smoke-tls.sh <directory with ghf and ghf-server> [.exe]
set -euo pipefail
export MSYS_NO_PATHCONV=1

bin=$(cd "$1" && pwd)
ext=${2:-}
# Native Windows programs need Windows paths in environment variables.
abs() { if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else printf '%s\n' "$1"; fi; }

work=$(mktemp -d)
cd "$work"

# A P-384 CA and a 127.0.0.1 certificate. These commands work with OpenSSL
# 1.1 and 3.x and with LibreSSL, which is what CI runners have. LibreSSL
# signs with SHA-1 unless told otherwise, and rustls refuses that.
openssl ecparam -name secp384r1 -out ec.pem
openssl req -x509 -new -newkey ec:ec.pem -nodes -sha384 -keyout ca.key -out ca.pem -days 1 -subj "/CN=ghf smoke CA" 2>/dev/null
openssl req -new -newkey ec:ec.pem -nodes -keyout key.pem -out server.csr -subj "/CN=127.0.0.1" 2>/dev/null
printf 'subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\n' > server.ext
openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -sha384 -days 1 -extfile server.ext -out cert.pem 2>/dev/null

port=$((20000 + RANDOM % 20000))
"$bin/ghf-server$ext" --data-dir data serve --listen "127.0.0.1:$port" \
  --tls-cert cert.pem --tls-key key.pem 2> server.log &
pid=$!
trap 'kill $pid 2>/dev/null || true' EXIT

git init -q repo
cd repo
GHF_CONFIG_DIR=$(abs "$work/cfg")
GHF_CA_CERT=$(abs "$work/ca.pem")
export GHF_CONFIG_DIR GHF_CA_CERT GHF_SYNC=manual
"$bin/ghf$ext" init --server "https://127.0.0.1:$port" --repository smoke/test < /dev/null > /dev/null

for _ in $(seq 1 50); do
  if "$bin/ghf$ext" trust < /dev/null > /dev/null 2>&1; then
    echo "smoke: ghf-server serves TLS and the client trusts it"
    exit 0
  fi
  if ! kill -0 "$pid" 2>/dev/null; then
    echo "smoke: ghf-server exited" >&2
    cat "$work/server.log" >&2
    exit 1
  fi
  sleep 0.2
done
echo "smoke: the client could not reach ghf-server" >&2
"$bin/ghf$ext" trust < /dev/null || true
cat "$work/server.log" >&2
exit 1
