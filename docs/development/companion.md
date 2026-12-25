# OpenNAS Companion

The companion serves its admin page, pairing API, and Apache WebDAV share over HTTPS on port 8443. Each device gets its own credential. A device can read and write the entire companion share, including files backed up by other devices.

## Run on a NAS

1. In the repository’s `companion/` directory, create separate `data` and `state` directories. Set their ownership to the UID and GID in the Compose `user` setting (default 1000:1000). The container needs write access to both.
2. Add `OPENNAS_PUBLIC_URL` to the service’s Compose `environment` before its first start. For example, use `https://nas.example.lan:8443` if that is how clients reach the NAS. The companion includes this hostname or IP address in its first certificate. Scope inbound access to your LAN with the NAS firewall and leave router port forwarding disabled.
3. Start the service with `docker compose -f companion/compose.yaml up --build -d` from the repository root. Obtain `state/tls/cert.pem` through the NAS filesystem or another trusted local channel and trust that certificate in the admin browser. Keep `state/tls/key.pem` private.
4. Open the configured HTTPS address at `/admin/` and create an admin password of at least 12 characters. Do this within 15 minutes of the first start. A restart keeps the original deadline. If the setup window closes before you set a password, stop the container and use a fresh state directory. Keep the data directory in place.
5. Choose **Link device**, copy the link, and paste it into OpenNAS on the device within five minutes. In the admin dashboard, use **Revoke** and confirm to disable that device on its next WebDAV request.

| Service environment variable | Default | Purpose |
| --- | --- | --- |
| `OPENNAS_NAME` | `OpenNAS` | Display name, up to 64 characters |
| `OPENNAS_PUBLIC_URL` | Incoming admin request host | HTTPS origin for links and the additional SAN on the first certificate |
| `OPENNAS_STATE_DIR` | `/state` | Writable identity, TLS, device and DAV lock storage |
| `OPENNAS_DATA_DIR` | `/data` | Writable WebDAV share |
| `OPENNAS_INTERNAL_LISTEN` | `127.0.0.1:8081` | Loopback admin and pairing listener behind Apache |

The admin and pairing routes accept private, link-local and loopback source addresses. Docker NAT can hide the original source address, so enforce the LAN boundary at the NAS. The Compose example uses a read-only root filesystem, a writable `/tmp` for Apache process files, and an unprivileged user. Keep the data and state mounts separate.

After five wrong passwords, or 20 from the whole network, sign-in is refused for 15 minutes. A browser that has signed in before has its own five attempts, so someone else's guesses can't lock it out. If you are locked out in a new browser, use one that has signed in before, wait, or restart the container.

Back up `state` privately. It holds the instance ID, TLS leaf and key, admin password hash and device credential hashes. The companion regenerates Apache’s password file from the persisted hashes at startup. Stop the companion before restoring state. Pairing links and admin sessions expire on restart.

The generated ECDSA P-256 certificate is valid for 825 days, starting one day before it is created. The extra day lets a device link even if its clock is a little behind the NAS. A certificate that already exists is never changed, because every linked device is pinned to it. If a device reports that its clock is behind the NAS, correct the clock. To replace it, stop the container, move the old `tls` directory to a protected location, and start the container to create a new leaf. Trust the new certificate in the admin browser and re-pair devices to confirm the new fingerprint. If a device still had files waiting, the app asks whether this is the same NAS before it uploads them there. Answer yes if you just replaced the certificate. After revoking and re-pairing without a new certificate, waiting files move over without a question. The image is built locally. To update, build the image again from the updated checkout and recreate the container with the same mounts.

## Share folders that are already on the NAS

Devices see only what is mounted under `/data`. To make existing folders available, add each one as its own volume in `companion/compose.yaml`:

```yaml
    volumes:
      - ./data:/data
      - ./state:/state
      - /volume1/Photos:/data/Photos:ro
      - /volume1/Documents:/data/Documents:ro
```

- Keep `:ro`. The apps can then open and save copies of those files, and nothing done on a phone can change them. Backups still go to the writable `./data` folder.
- The Compose `user` needs read access to each folder.
- **Every linked device sees every mounted folder.** There are no per-person permissions, so leave out anything the whole household shouldn't see.

## Away from home

The companion is for the home network. Don't forward its port on the router. To reach it from elsewhere, use a VPN that connects the phone to the home network, such as WireGuard on the router, or Tailscale on an always-on machine that advertises the NAS's address as a [subnet route](https://tailscale.com/kb/1019/subnets).

1. Link the device at home first. Linking works only from private network addresses.
2. Away from home, turn on the VPN and open the app. The app keeps using the address it was linked with, so the VPN must reach that same address.

This hasn't been tested on a real network yet.

## Loopback development check

Build with Docker, or with rootless Podman using `--format=docker` to retain the image healthcheck.

```sh
docker build -f companion/Dockerfile -t opennas-companion:local .
mkdir -p target/companion-smoke/{data,state}
docker run --detach --rm --name opennas-companion-smoke \
    --user 1000:1000 --read-only --cap-drop ALL \
    --security-opt=no-new-privileges --tmpfs /tmp \
    --publish 127.0.0.1:18443:8443 \
    --volume "$PWD/target/companion-smoke/data:/data" \
    --volume "$PWD/target/companion-smoke/state:/state" \
    opennas-companion:local
```

Once the healthcheck passes, query the pairing API and compare the leaf fingerprint to the fingerprint displayed after admin setup. Use synthetic credentials for this check.

```sh
cert="$PWD/target/companion-smoke/state/tls/cert.pem"
curl --fail --cacert "$cert" --resolve localhost:18443:127.0.0.1 \
    https://localhost:18443/pair/v1/info
openssl s_client -connect 127.0.0.1:18443 -servername localhost \
    -verify_hostname localhost -verify_return_error -CAfile "$cert" </dev/null |
    openssl x509 -noout -fingerprint -sha256
docker stop opennas-companion-smoke
```

The development run assumes your mount directories are writable by UID/GID 1000 inside the container. With rootless Podman on a UID/GID 1000 host, use `--userns=keep-id` to preserve that ownership.

## Gate P integration suite

```sh
scripts/companion-test-env.sh test
scripts/companion-test-env.sh test
scripts/companion-test-env.sh down
```

The fixture publishes HTTPS on `127.0.0.1:18443` and keeps data and state in tmpfs. The script prefers a working Docker engine and falls back to Podman. Set `CONTAINER_ENGINE` to choose the executable explicitly. Use `up` to start just the release fixture with empty state. Its public certificate is copied to `target/companion-test/cert.pem` for the local tests.

The release image runs the HTTPS admin, pairing, backup and restore tests, then the existing WebDAV transport suite with a credential issued by the companion. Both image runs receive `OPENNAS_TOKEN_TTL_SECS=0`. The release tests check that a link still has its five-minute lifetime and can be claimed. The separate `test-ttl` Docker target enables the Cargo feature for the expiry test, which issues an immediately expired link and verifies rejection without waiting. `test` leaves the last fixture available for log inspection until `down`.
