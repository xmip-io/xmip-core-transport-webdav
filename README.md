# xmip-core-transport-webdav

WebDAV (Web Distributed Authoring and Versioning) transport: a collection
over HTTP, each member a file. A Receive Location lists its collection and
takes each member as a Stream; a Send Location PUTs each Message into its
collection as a member. LOCK is the native claim (ADR-0024), so two nodes
never take one member twice. A technology of
[xmip-core-transport](https://github.com/xmip-io/xmip-core-transport).

A Location's address is its collection's URL, `webdav://host:port/orders`,
read by `net::Endpoint` under this technology's schemes: `webdav://` is
`http://` on the wire and `webdavs://` is `https://`. Every method — a
send's PUT, a receive's PROPFIND, LOCK, GET and DELETE, a claim's LOCK and
UNLOCK — is HTTP/1.1 on the http technology's kept connections
(`endpoint::Connections`), opened once per server and replaced where the
server closed one.

`WebDavTransport` implements `ResourceClaim`: a claim LOCKs the member, its
lock token the claim token, and a release UNLOCKs it. `Session` is one
client's worth of WebDAV server over a `Store`, in the clear: the far end
this crate's tests and its loopback stand.

## Acknowledgement

A receive lists the collection and LOCKs each member it hands up — the lock is the claim, so no other node takes it while its cycle runs — and deletes nothing. The member is read by a GET when the runtime first pulls its body, one member at a time. On `Accepted` it is deleted with its lock token, which takes the lock with it (RFC 4918 section 9.6). On `Refused` it is unlocked and left in the collection: a refusal is not a consumption, and a Stream refused at a transport gate was never written to the Ledger, so the member is the only copy. The Location remembers it by its href with its stamp — the `getetag` PROPFIND reports, or else its `getlastmodified` with its `getcontentlength` (`transport::Refused`) — and does not lock or take it again while it lies there unchanged; written again, it is a new arrival. A server that reports none of the three gives no stamp, and there a refused member is taken, and refused, again on every receive — never lost. The memory is the node process's, so a node started again takes it once more. On `Failed` it is unlocked and left in the collection for the next receive. A member whose verdict never comes stays locked until the lock lapses and is then taken again.

The lock — a receive's, and a claim's — is asked to hold for `lock_timeout`, written as the LOCK's `Timeout: Second-<n>` header (RFC 4918 section 10.7; the server may grant less). It must outlast the longest receive cycle: a lock that lapses mid-cycle lets another node take the member too. A failure or a refusal adds one UNLOCK to the LOCK, GET and DELETE a receive makes.

## What a send writes

A Send Location sends to the empty target (`Configured::own_target`, `transport::destination::OWN`), its collection. Each Message is PUT there as one member, named as the file family names a file (`transport::file_name::Naming::placed`; ADR-0024, amendment 2026-12-02): the name it was received under, else the Location's `name` pattern, else its identifier. A name that is a path rather than a member (`..`, `sub/order.edi`) is refused in words, permanently, and nothing is put. The member's path is percent-encoded, every byte outside RFC 3986's unreserved set of a segment escaped (`codec::percent`), so `order 7.edi` is the member `order%207.edi`. A member already of the name is written over. A test or a tool that sends bytes it holds names the member itself, a name inside the collection or `webdav://host:port/path/name`.

The `PUT` is written as the Message is read from Xmip Storage (`Sending::Streamed`), framed by the Message's length before its first byte and never gathered (`endpoint::Connections::exchange_from`). `tests/bounded.rs` holds it there: a 16 MiB member arrives whole while the process holds under a mebibyte.

```toml
[[send_locations]]
name = "Billing"
address = "webdav://files.example:8080/billing"   # /billing/order-1001.edi, for order-1001.edi dropped in
[send_locations.settings]
name = "order-{message}.edi"     # /billing/order-<identifier>.edi, for one received otherwise
```

## Security

- **The wire.** Xmip's TLS (`xmip-core-library-tls`) both ways for a
  `webdavs://` collection, the server's certificate checked; a `webdav://`
  one is in the clear. A Receive Location polls as a client, so each side
  connects out. TLS is this crate's `tls` feature, which `xmip-service`
  links.
- **What it presents.** Nothing: no `Authorization` header and no client
  certificate. Naming a `secret` refuses the Location as the node starts.
- **Not spoken yet.** HTTP authentication, which the http technology
  presents already, and a TLS client certificate: a WebDAV server that
  demands either refuses Xmip (open problem 278).

## The declaration

`src/declaration.rs` declares the settings and the schemes `webdav` and
`webdavs`, which `Configured` reads; the crate builds with its `declaration`
feature alone, as the capability's guide says:
[The declaration](https://github.com/xmip-io/xmip-core-transport/blob/main/doc/adding-a-transport.md#the-declaration).
`LOCK_TIMEOUT` is declared there too, and the code locks for it from there.
The `tls` feature, which is code, turns the default on with it.

| setting | side | default | what it sets |
| --- | --- | --- | --- |
| `timeout` | both | optional | the wait on a server that stops mid-answer |
| `lock_timeout` | both | 600 seconds | how long each LOCK asks to be held |
| `name` | send | optional | the member's name for a Message received without one |

## Verification

The included workflow is manual-only and calls the versioned shared workflow at
`xmip-io/.github@v1`.
