#!/usr/bin/env bash
set -euo pipefail

project_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$project_root"
test_dir="$project_root/target/webdav-test"
tls_dir="$test_dir/tls"

# Synthetic, non-secret test credentials for the loopback fixture only.
test_user=opennas-test
test_password=opennas-test-password
other_user=opennas-other
other_password=opennas-other-password

certs() (
    umask 077
    mkdir -p "$tls_dir"
    cd -- "$tls_dir"

    if [[ -s ca.pem && -s ca.key && -s server.pem && -s server.key ]] &&
        openssl verify -CAfile ca.pem -verify_ip 127.0.0.1 -purpose sslserver server.pem >/dev/null 2>&1
    then
        return
    fi

    openssl req -new -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
        -days 1 -sha256 -subj '/CN=OpenNAS WebDAV Test CA' \
        -addext 'basicConstraints=critical,CA:TRUE' \
        -addext 'keyUsage=critical,keyCertSign,cRLSign' \
        -keyout ca.key -out ca.pem

    openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
        -subj '/CN=localhost' -keyout server.key -out server.csr
    openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial \
        -days 1 -sha256 -out server.pem -extfile <(cat <<'EXTENSIONS'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EXTENSIONS
    )
)

compose() {
    docker compose -f "$project_root/compose.yaml" "$@"
}

htpasswd() {
    local image test_entry other_entry
    mkdir -p "$test_dir"
    image="$(compose config --images)"
    test_entry="$(docker run --rm --network none --entrypoint htpasswd "$image" -nbB "$test_user" "$test_password")"
    other_entry="$(docker run --rm --network none --entrypoint htpasswd "$image" -nbB "$other_user" "$other_password")"
    printf '%s\n' "$test_entry" "$other_entry" > "$test_dir/htpasswd"
    chmod 0644 "$test_dir/htpasswd"
}

up() {
    certs
    htpasswd
    # A fresh container loads the current certificates and starts with empty DAV roots.
    compose up -d --wait --wait-timeout 30 --force-recreate
}

test_env() {
    printf 'export OPENNAS_TEST_WEBDAV_URL=%q\n' 'https://127.0.0.1:8443/dav/test/'
    printf 'export OPENNAS_TEST_WEBDAV_OTHER_URL=%q\n' 'https://127.0.0.1:8443/dav/other/'
    printf 'export OPENNAS_TEST_CA=%q\n' "$tls_dir/ca.pem"
    printf 'export OPENNAS_TEST_WEBDAV_USER=%q\n' "$test_user"
    printf 'export OPENNAS_TEST_WEBDAV_PASSWORD=%q\n' "$test_password"
    printf 'export OPENNAS_TEST_WEBDAV_OTHER_USER=%q\n' "$other_user"
    printf 'export OPENNAS_TEST_WEBDAV_OTHER_PASSWORD=%q\n' "$other_password"
}

case "${1:-}" in
    certs) certs ;;
    htpasswd) htpasswd ;;
    up) up ;;
    down) compose down -v ;;
    env) test_env ;;
    test)
        up
        eval "$(test_env)"
        if ! cargo --version >/dev/null 2>&1 && command -v mise >/dev/null 2>&1; then
            exec mise x rust@1.100.0 -- cargo test -p opennas-integration-tests --locked
        fi
        exec cargo test -p opennas-integration-tests --locked
        ;;
    *)
        printf 'Usage: %s {certs|htpasswd|up|down|env|test}\n' "$0" >&2
        exit 2
        ;;
esac
