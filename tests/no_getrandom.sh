#!/usr/bin/env bash
# Check that BINARY survives sending Sentry reports on systems where the
# getrandom system call fails, as on Linux before 3.17 and in some sandboxes.
# Needs strace and openssl.
# Usage: tests/no_getrandom.sh BINARY [OUTDIR]
set -euo pipefail
binary=$1
out=${2:-test-out}/no-getrandom
port=${PORT:-18443}
tests=$(dirname "$0")
python3 "$tests/make_azw3.py" "$out"
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=localhost \
    -keyout "$out/key.pem" -out "$out/cert.pem" 2> /dev/null
# The certificate isn't trusted, so nothing is delivered, but starting the
# handshake is what needs random numbers.
openssl s_server -accept "$port" -key "$out/key.pem" -cert "$out/cert.pem" -www > "$out/server.log" 2>&1 &
server=$!
trap 'kill "$server"' EXIT
sleep 1
unset HTTPS_PROXY https_proxy HTTP_PROXY http_proxy AZW2EPUB_NO_SENTRY DO_NOT_TRACK
export SENTRY_DSN=https://key@localhost:$port/1
for error in ENOSYS EPERM; do
    strace -f -o "$out/$error.trace" -e 'trace=getrandom,?open,openat,connect' \
        -e inject=getrandom:error=$error "$binary" --force "$out/kf8.azw3"
    grep -q "connect(.*htons($port)" "$out/$error.trace" || { echo "no report was attempted" >&2; exit 1; }
    grep -q '/dev/urandom' "$out/$error.trace" || { echo "/dev/urandom was not used" >&2; exit 1; }
done
echo "no_getrandom: ok"
