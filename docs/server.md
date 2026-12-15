# Running ghf-server

`ghf-server` is the canonical store for checkpoints and traces. It is one binary plus a data directory. It holds no Git data.

## Data directory

| File | Contents |
|---|---|
| `server.db` | SQLite database holding traces, checkpoints, objects, tokens, retention policy and pending-client reports |
| `server-id` | Stable id for this server instance; clients pin it when they trust the server |

**Back up** with SQLite's online backup while the server runs:

```bash
sqlite3 /var/lib/ghf/server.db ".backup /backups/ghf-$(date +%F).db"
```

You can also stop the server and copy the directory. **Restore** by putting `server.db` and `server-id` back.

**Keep `server-id` with the database.** If it changes, every client refuses to talk to the server (`E_SERVER_MISMATCH`) until someone runs `ghf trust` again.

## Serve

```bash
ghf-server --data-dir /var/lib/ghf serve \
  --listen 0.0.0.0:7878 \
  --tls-cert /etc/ghf/cert.pem --tls-key /etc/ghf/key.pem
```

**TLS.** Clients require `https://` for any host other than localhost. You have two options:
- Pass `--tls-cert` and `--tls-key` (PEM), and the server terminates TLS itself.
- Run it on loopback behind a reverse proxy that terminates TLS.

**Post-quantum TLS.** When the server terminates TLS itself, it speaks TLS 1.3 only, and the only key exchange it accepts is the post-quantum hybrid X25519MLKEM768 (ML-KEM-768 combined with X25519). The ghf client offers only that hybrid too. Clients from 0.1.0-rc.4 or earlier, and other TLS clients without ML-KEM, are refused with a handshake failure; clients from 0.1.0-rc.5 already offer the hybrid. To let them in while you upgrade them, pass `--tls-allow-classical`; on the client side, `GHF_TLS_ALLOW_CLASSICAL=1` does the same.

Behind a reverse proxy, the proxy must offer X25519MLKEM768, or ghf clients cannot connect to it. For nginx, that means OpenSSL 3.5 or later and `ssl_ecdh_curve X25519MLKEM768:X25519;`. Caddy and other servers built with Go 1.24 or later offer it by default. Otherwise, set `GHF_TLS_ALLOW_CLASSICAL=1` on the clients. [Upgrading](upgrading.md) shows how to check a proxy.

**Certificates.** Use an ML-DSA key where you can, otherwise RSA 3072 or larger, or ECDSA P-384. A key on P-256 or Ed25519, or RSA below 3072 bits, still works but is the weakest link once key exchange is post-quantum. Public CAs do not issue ML-DSA certificates yet, so an ML-DSA certificate comes from a private CA. Each client saves that CA for the server with `ghf trust --ca-cert ca.pem`, and then checks the server against it instead of the public roots. `GHF_CA_CERT` does the same for every server without a saved CA. To make a CA and a server certificate with OpenSSL 3.5 or later:

```bash
# Once: the CA. Keep ca.key offline.
openssl req -x509 -new -newkey ml-dsa-65 -nodes -keyout ca.key -out ca.pem \
  -days 3650 -subj "/CN=ghf private CA"

# For each server: a key and a certificate the CA signs.
openssl req -new -newkey ml-dsa-65 -nodes -keyout key.pem -out server.csr -subj "/CN=ghf.example.com"
printf 'subjectAltName=DNS:ghf.example.com\nextendedKeyUsage=serverAuth\nbasicConstraints=critical,CA:FALSE\n' > server.ext
openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 397 \
  -extfile server.ext -out cert.pem
```

Serve with `--tls-cert cert.pem --tls-key key.pem`, copy `ca.pem` to each client and run `ghf trust --ca-cert ca.pem` there. Browsers do not accept ML-DSA certificates yet. If people use the web viewer, put it behind a proxy with a public certificate, or give the server an RSA 3072 or P-384 certificate instead.

**Settings.** Every flag also reads an environment variable:

| Setting | Flag | Variable |
|---|---|---|
| Data directory | `--data-dir` | `GHF_DATA_DIR` |
| Listen address | `--listen` | `GHF_LISTEN` |
| TLS certificate | `--tls-cert` | `GHF_TLS_CERT` |
| TLS key | `--tls-key` | `GHF_TLS_KEY` |
| Also accept clients without post-quantum key exchange | `--tls-allow-classical` | `GHF_TLS_ALLOW_CLASSICAL` |

The server logs to stderr.

## Tokens

Clients authenticate with bearer tokens. Each token is scoped to one or more repositories.

```bash
ghf-server --data-dir /var/lib/ghf token create --name fleet --repos 'acme/*'
ghf-server --data-dir /var/lib/ghf token create --name alice --repos 'acme/api,acme/web'
ghf-server --data-dir /var/lib/ghf token list
ghf-server --data-dir /var/lib/ghf token revoke --name alice
```

**Scope syntax:**
- `owner/name` matches one repository.
- `owner/*` matches every repository of an owner.
- `*` matches everything.

**Read-only tokens:** add `--read-only` to `token create`. Such a token can fetch objects, traces, checkpoints and policy, but every route that changes state refuses it with `E_AUTH`: object uploads (including `objects/missing`), trace and checkpoint pushes, holds, pending reports and prune. Use one for the browser viewer and for auditors. `ghf sync` needs a read-write token, because it reports pending traces on every run.

```bash
ghf-server --data-dir /var/lib/ghf token create --name audit --repos 'acme/*' --read-only
```

**Storage:** the server stores only a BLAKE3 hash of each token. `create` prints the token once. `token list` shows whether each token is `read-only` or `read-write`.

**On clients,** set `GHF_TOKEN`, or run `echo "$TOKEN" | ghf login`. `login` saves the token to `~/.config/ghf/credentials.toml` with mode 0600.

## Retention

**When a trace becomes eligible for pruning:**
- **Finalized traces:** `--after-finalize` after finalization. The default is `30d`.
- **Closed traces that are never finalized:** `--unfinalized-cap` after closing. The default is `90d`. Clients warn 7 days before the cap.
- **Open traces:** never.

**Pruning skips:**
- Traces with an active hold, including `pin`.
- Traces that any client has reported as having unsynced checkpoints. A client reports on every sync. A report older than `--pending-max-age` (default `30d`, on `serve` and `prune`) is ignored, so a client that stopped syncing cannot block pruning forever; the server logs each report it ignores.
- Checkpoints that a retained fork was created from. These are kept so the fork stays restorable.

**Per-repository overrides:**

```bash
ghf-server --data-dir /var/lib/ghf policy acme/api --after-finalize 14d --unfinalized-cap 60d
```

**Prune runs:**
- **Automatic:** the server prunes every hour. Change this with `--prune-interval`; `0s` disables it.
- **By a client:** `ghf prune` runs it for that client's repository.
- **By hand:**

```bash
ghf-server --data-dir /var/lib/ghf prune --dry-run
```

**Garbage collection:** after pruning, objects that no retained checkpoint references are deleted. Objects younger than an hour are kept, because an upload may still be in flight. `GHF_GC_GRACE` changes that window, for example `GHF_GC_GRACE=10m`. Pruning never touches Git.

## Viewing traces in a browser

The server has a read-only web viewer at `/ui`, for example `https://ghf.example.com/ui`. It shows what agents tried:

- **Repository:** every trace with its state, writers, checkpoint count, last activity and final commit.
- **Trace:** a timeline of checkpoints with time, author, message, annotations and changed files. `tests=pass` and `tests=fail` are highlighted. Forks link to the checkpoint they started from.
- **Diff:** a checkpoint against its parent, or any two checkpoints. Binary files are noted, not shown.
- **Files:** the tree and any file as it was at a checkpoint.

**Sign in** by pasting a token once. Create a read-only one for this. The browser keeps it in an `HttpOnly`, `SameSite=Strict` cookie for 30 days, marked `Secure` when the server terminates TLS or a proxy sends `X-Forwarded-Proto: https`. The viewer shows only the repositories the token's scope covers, and it has no write actions.

**Links are stable** and safe to share with anyone who has a token for the repository:

| Page | URL |
|---|---|
| Traces | `/ui/{owner}/{name}` |
| Timeline | `/ui/{owner}/{name}/traces/{trace_id}` |
| Checkpoint and its diff | `/ui/{owner}/{name}/checkpoints/{checkpoint_id}` |
| Diff of two checkpoints | `/ui/{owner}/{name}/diff?from={a}&to={b}` |
| File at a checkpoint | `/ui/{owner}/{name}/checkpoints/{checkpoint_id}/files/{path}` |

Pruned checkpoints and their content are gone, so links to them return 404.

## API

HTTP/JSON. Repository routes live under `/v1/repos/{owner}/{name}/`. See [`proto/src/api.rs`](../proto/src/api.rs) for the route table and types.

- **Health check:** `GET /v1/info` needs no authentication. Use it for health checks.
- **Content:** objects are zstd-compressed and content-addressed with BLAKE3. The server verifies every upload against its id.
- **Checkpoint check:** a checkpoint is accepted only when its whole manifest closure is present.
- **Trace check:** `PUT traces/{id}` refuses a record whose fields do not fit its state with `E_USAGE` (HTTP 400). An open trace has no `closed_at`, `finalized_at`, `final_commit`, `abandoned` or `pruned_at`. A closed trace has `closed_at` and no finalize or prune fields. A finalized trace has `finalized_at`, exactly one of `final_commit` and `abandoned`, and no `pruned_at`. A pruned trace has `pruned_at`.
- **Trace merge:** states only move forward and the first finalize wins. Only the server prunes: a pushed `pruned` record is stored as `finalized` if it was finalized, else `closed`, without `pruned_at`. The reply is the stored record, so the client sees what won.
