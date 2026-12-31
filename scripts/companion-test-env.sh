#!/usr/bin/env bash
set -euo pipefail

project_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$project_root"
test_dir="$project_root/target/companion-test"
name=opennas-companion-test
image=opennas-companion:gate-p
expiry_image=opennas-companion:gate-p-expiry
origin=https://127.0.0.1:18443/

select_engine() {
    if [[ -n "${CONTAINER_ENGINE:-}" ]]; then
        engine="$CONTAINER_ENGINE"
        "$engine" info >/dev/null
    elif docker info >/dev/null 2>&1; then
        engine=docker
    elif podman info >/dev/null 2>&1; then
        engine=podman
    else
        printf 'Gate P needs a working Docker or Podman engine\n' >&2
        exit 1
    fi

    is_podman=false
    if [[ "$(basename -- "$engine")" == podman ]]; then
        is_podman=true
    fi
}

build() {
    local tag="$1"
    shift
    local options=()
    if "$is_podman"; then
        options+=(--format=docker --layers)
    fi
    "$engine" build "${options[@]}" "$@" -f companion/Dockerfile -t "$tag" .
}

down() {
    if "$engine" container inspect "$name" >/dev/null 2>&1; then
        "$engine" stop "$name"
        # --rm finishes in the background, and the name stays taken until it does.
        for _ in {1..150}; do
            "$engine" container inspect "$name" >/dev/null 2>&1 || return 0
            sleep 0.2
        done
        printf 'The previous companion fixture is still being removed\n' >&2
        return 1
    fi
}

wait_for_health() {
    local id="$1" started_at="$2"
    if "$is_podman"; then
        timeout 45 "$engine" wait --condition healthy,unhealthy,exited "$id" >/dev/null
        [[ "$("$engine" inspect --format '{{.State.Health.Status}}' "$id")" == healthy ]]
        return
    fi

    # Docker wait only reports exits. Replay events from before launch so a
    # fast initial healthcheck cannot beat the subscription.
    local stream watcher event
    exec {stream}< <(exec timeout 45 "$engine" events --since "$started_at" \
        --filter type=container --filter "container=$id" --format '{{.Action}}')
    watcher=$!
    while IFS= read -r event <&"$stream"; do
        case "$event" in
            'health_status: healthy'|'health_status: unhealthy'|die) break ;;
        esac
    done
    exec {stream}<&-
    kill "$watcher" 2>/dev/null || true
    wait "$watcher" 2>/dev/null || true
    [[ "$event" == 'health_status: healthy' ]]
}

start() {
    local tag="$1" id started_at
    local mounts=(
        --tmpfs /data:size=64m,uid=1000,gid=1000,mode=0750,nosuid,nodev,noexec
        --tmpfs /state:size=4m,uid=1000,gid=1000,mode=0750,nosuid,nodev,noexec
    )
    if "$is_podman"; then
        # Podman sets ownership from the image user via its tmpfs chown option.
        mounts=(
            --mount type=tmpfs,dst=/data,tmpfs-size=64m,tmpfs-mode=0750,U,nosuid,nodev,noexec
            --mount type=tmpfs,dst=/state,tmpfs-size=4m,tmpfs-mode=0750,U,nosuid,nodev,noexec
        )
    fi
    # An existing folder shared read-only, as docs/development/companion.md recommends.
    mkdir -p "$test_dir/existing"
    printf 'A file that was already on the NAS\n' > "$test_dir/existing/note.txt"
    chmod -R a+rX "$test_dir/existing"
    mounts+=(--volume "$test_dir/existing:/data/Existing:ro")
    down
    started_at="$(date -u +%FT%T.%NZ)"
    # Require both the Rust listener and Apache's real, verified TLS handshake.
    id="$("$engine" run --detach --rm --name "$name" --read-only \
        --cap-drop ALL --security-opt no-new-privileges \
        --publish 127.0.0.1:18443:8443 \
        --tmpfs /tmp:mode=1777,nosuid,nodev,noexec \
        "${mounts[@]}" \
        --env "OPENNAS_PUBLIC_URL=$origin" --env OPENNAS_TOKEN_TTL_SECS=0 \
        --health-interval 1s --health-timeout 3s --health-retries 10 \
        --health-cmd 'opennas-companion healthcheck && openssl s_client -connect 127.0.0.1:8443 -verify_ip 127.0.0.1 -verify_return_error -CAfile /state/tls/cert.pem </dev/null >/dev/null 2>&1' \
        "$tag")"
    if ! wait_for_health "$id" "$started_at"; then
        printf 'Companion fixture did not become healthy\n' >&2
        "$engine" logs "$id" >&2 || true
        return 1
    fi
    mkdir -p "$test_dir"
    "$engine" exec "$id" cat /state/tls/cert.pem > "$test_dir/cert.pem"
}

up() {
    build "$image"
    start "$image"
}

run_tests() {
    local cargo_command=(cargo)
    if command -v mise >/dev/null 2>&1; then
        cargo_command=(mise x rust@1.100.0 -- cargo)
    fi
    "${cargo_command[@]}" test --locked -p opennas-integration-tests --features companion-tests "$@"
}

test_suite() {
    # All credential values are synthetic and are used only on loopback.
    export OPENNAS_TEST_COMPANION_URL="$origin"
    export OPENNAS_TEST_COMPANION_CERT="$test_dir/cert.pem"
    export OPENNAS_TEST_COMPANION_ADMIN_PASSWORD=opennas-gate-p-test-password

    up
    run_tests --test gate_p_pairing --test gate_p_phone --test gate_p_large_upload --test webdav_transport
    build "$expiry_image" --target test-ttl
    start "$expiry_image"
    run_tests --test gate_p_expiry
}

case "${1:-}" in
    up) select_engine; up ;;
    test) select_engine; test_suite ;;
    down) select_engine; down ;;
    *)
        printf 'Usage: %s {up|test|down}\n' "$0" >&2
        exit 2
        ;;
esac
