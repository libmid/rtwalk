Rtwalk is a simple forum application written in rust using surrealdb.

Some features of rtwalk:
- Account creation and email verification.
- Edit account, forum, post, comment after creation.
- Media upload.
- Support for global admin and forum moderator (can be bot).
- User created forum.
- Full text search.
- Graphql api
- Support for bot accounts
- Real time post/comment updates via websockets and SSE
- Multi level comments
- Video/voice channel support using [misosoup](https://github.com/midatindex0/misosoup)

For a frontend, checkout [dreamh](https://github.com/midatindex0/dreamh).
For a python client/bot library check [rtlink](https://github.com/midatindex0/rtlink).

### Usage:

#### Required environment variables:
- `DB_URL` (e.g. `127.0.0.1:8000`)
- `REDIS_URL` (e.g. `127.0.0.1:6379`)
- `COOKIE_KEY` (at least 64 bytes string)

#### Optional environment variables:
- `DB_USER` (default `root`)
- `DB_PASSWORD` (default `root`)
- `DB_NS` (default `dev`)
- `DB_NAME` (default `rtwalk`)
- `COOKIE_SECURE` (default `true`; set `false` or `0` for local HTTP development)
- `CORS_ORIGINS` (comma-separated origins)
- `SITE_NAME` (default `DreamH`)
- `RTE_URL` (default `http://127.0.0.1:4001/rte`)
- `MISOSOUP_URL` (default `ws://localhost:4002/ws`) to use VC
- `SMTP_ENABLED` (default `false`; set `true` or `1` to enable email sending with `SMTP_FROM_NAME`, `SMTP_FROM`, `SMTP_USERNAME`, `SMTP_PASSWORD`, `SMTP_RELAY`, `SMTP_PORT`)

Initialize the SurrealDB tables and full-text search indexes using `scripts/schema.surql` or `scripts/db.sh`.

Clone the repo, compile and run it.

```sh
git clone https://github.com/libmid/rtwalk
cd rtwalk/
cargo build --release
./target/release/rtwalk --host 0.0.0.0 --port 4001
```

The server starts at `127.0.0.1:4001` by default.

- GraphiQL interface at `GET /`
- GraphQL API at `POST /`
- GraphQL subscriptions (WebSocket) at `/ws`
- Real-time events (SSE) at `POST /rte`
