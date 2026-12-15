# Upgrading to post-quantum TLS

This guide covers the upgrade from 0.1.0-rc.5 or earlier to the release that requires post-quantum key exchange. That release changes three things:

- **Key exchange.** The client and the server accept only the hybrid X25519MLKEM768 (ML-KEM-768 combined with X25519) and refuse classical key exchange.
- **Private CAs.** `ghf trust --ca-cert` saves a private CA for one server, so that server can use an ML-DSA certificate.
- **Signed releases.** Each release archive comes with an ML-DSA-65 signature.

Nothing stored changes. `server.db`, tokens, local stores, `.ghf` files and trusted servers carry over as they are. To roll back, reinstall the previous binaries.

## Who is affected

| Your setup | After the upgrade | What to do |
|---|---|---|
| Clients on 0.1.0-rc.5 | Unaffected. They already offer X25519MLKEM768. | Upgrade when convenient. |
| Clients on 0.1.0-rc.4 or earlier | Refused with a handshake failure. | Upgrade them, or run the server with `--tls-allow-classical` until you have. |
| Server behind a reverse proxy | The proxy chooses the key exchange. If it lacks ML-KEM, new clients are refused. | [Check the proxy](#1-check-your-reverse-proxy) before upgrading clients. |
| Server on 0.1.0-rc.4 or earlier, from a release archive, with `--tls-cert` | That server never ran: it exited with `Could not automatically determine the process-level CryptoProvider`. You are behind a proxy. | See the reverse proxy row. |
| Server on `http://localhost` | Unaffected. No TLS. | Nothing. |
| The web viewer | Browsers must offer X25519MLKEM768. Current Chrome, Edge, Firefox and Safari do. | Nothing, unless your users run old browsers. |

## Upgrade order

### 1. Check your reverse proxy

Skip this step if `ghf-server` terminates TLS itself. Otherwise, from any machine with OpenSSL 3.5 or later:

```bash
openssl s_client -connect ghf.example.com:443 -groups X25519MLKEM768 </dev/null 2>&1 | grep "Negotiated TLS1.3 group"
```

`Negotiated TLS1.3 group: X25519MLKEM768` means the proxy is ready. A handshake failure (`SSL alert number 40`) means it is not. To fix it:

- **nginx:** build or install it against OpenSSL 3.5 or later, and set `ssl_ecdh_curve X25519MLKEM768:X25519;` in the server block. Keeping `X25519` in the list lets other TLS clients still connect.
- **Caddy, Traefik and other Go servers:** Go 1.24 and later offer X25519MLKEM768 by default, so upgrading to a release built with Go 1.24 or later is enough.
- **A proxy you cannot change:** set `GHF_TLS_ALLOW_CLASSICAL=1` on every client. This keeps the connection working, but without post-quantum protection.

### 2. Upgrade the server

Install the new `ghf-server` and restart it. If any client is still on 0.1.0-rc.4 or earlier, start it with `--tls-allow-classical` (or `GHF_TLS_ALLOW_CLASSICAL=1`) for now. Check a machine's version with `ghf --version`.

### 3. Upgrade the clients

Install the new `ghf` on every machine. No other step is needed: `ghf login`, `ghf trust` and `.ghf` stay as they are.

### 4. Remove `--tls-allow-classical`

Once every client is current, restart the server without `--tls-allow-classical`. From then on it refuses classical key exchange.

## Moving to an ML-DSA certificate (optional)

An ML-DSA certificate makes server authentication post-quantum too. Public CAs do not issue ML-DSA certificates yet, so this needs a private CA. Do the steps in this order, or clients will reject the new certificate:

1. **Upgrade every client.** Clients on 0.1.0-rc.5 and earlier cannot trust a private CA.
2. **Create the CA and the certificate.** Use the commands in [Certificates](server.md#serve).
3. **Give each client the CA.** Copy `ca.pem` to each machine. The server still has its old certificate, so save a bundle that trusts both the old and the new one: `cat ca.pem /etc/ssl/cert.pem > ghf-ca.pem` on macOS (`/etc/ssl/certs/ca-certificates.crt` on Debian and Ubuntu), then `ghf trust --ca-cert ghf-ca.pem`.
4. **Switch the server.** Restart it with the new `--tls-cert` and `--tls-key`.

Clients do not need to trust the server again. ghf identifies a server by the id in its data directory, not by its certificate.

After the switch, run `ghf trust --ca-cert ca.pem` on each client to trust only the private CA for this server. A CA saved with `--ca-cert` applies to that server alone, so other servers the machine uses keep the public roots. `GHF_CA_CERT` sets one CA file for every server without a saved CA; use it only when every server shares the CA.

Browsers do not accept ML-DSA certificates yet. If people use the web viewer, serve it through a proxy with a public RSA 3072 or P-384 certificate.

## Verifying downloads

From this release on, check each download against [release-key.pem](release-key.pem) as the [README](../README.md#install) shows. Earlier releases have no signatures.

## Troubleshooting

| Error | Cause | Fix |
|---|---|---|
| `received fatal alert: HandshakeFailure (the server may not support post-quantum key exchange X25519MLKEM768; …)` | A new client reached a server or proxy without ML-KEM. | [Check the proxy](#1-check-your-reverse-proxy), or set `GHF_TLS_ALLOW_CLASSICAL=1`. |
| `received fatal alert: HandshakeFailure` from a client on 0.1.0-rc.4 or earlier | The new server refuses its classical key exchange. | Upgrade the client, or run the server with `--tls-allow-classical`. |
| `invalid peer certificate: UnknownIssuer` | The server's certificate comes from a CA the client does not trust. | Run `ghf trust --ca-cert` with the CA's PEM file. |
| `--ca-cert …` or `GHF_CA_CERT …` with `E_CONFIG` | The file is missing or holds no certificate. | Fix the path, or the file's contents. |
