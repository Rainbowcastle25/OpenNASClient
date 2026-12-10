# Test fixtures

`v1-self-signed-rsa.*` is a throwaway, test-only X.509 **version 1** self-signed
RSA-2048 certificate and key, shaped like the default certificate UGREEN NAS units
ship for WebDAV. It is used only by unit tests in `src/tls.rs` and protects nothing.

Regenerate with OpenSSL 3.2 or newer:

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out v1-self-signed-rsa.key.pem
openssl req -new -x509v1 -key v1-self-signed-rsa.key.pem -subj "/CN=UGREEN" -days 36500 \
  -out v1-self-signed-rsa.crt.pem
```

`other-rsa.key.pem` is an unrelated test-only RSA key. Tests use it to sign a
handshake that presents the pinned certificate with the wrong key.
