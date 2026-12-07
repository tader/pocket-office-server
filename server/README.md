See the [repository README](../README.md) for configuration, layout and test instructions.

## App store catalog

`GET /v1/store/catalog` uses the existing device bearer token. It returns an
entry for Pocket Office, FreeCell and standalone Chat under `releases`. Each
entry contains `release` (GitHub-compatible metadata, or JSON null if no stable
release was found on a cold lookup) and an optional `issue` (`rate-limit`,
`permission` or `unavailable`). An issue can accompany cached metadata. The
top-level `retryAfter` is the remaining shared rate-limit delay in seconds,
when active.

The server checks only the three public distribution repositories and never
follows metadata redirects. A successful check is fresh for 15 minutes.
Conditional requests revalidate cached metadata, which can be served for up to
seven days during upstream failures, including an ambiguous 404 after a
successful release lookup. This process-local cache is shared across devices.
GitHub may also return 404 for inaccessible resources. A cold 404 indicates
that the lookup found no stable release. APKs are downloaded directly by the
app and verified on-device.

Public anonymous GitHub access is the default. To authenticate, choose one of
these server-side paths.

- `POCKET_STORE_SWITCHBOARD_CONNECTION` selects a dedicated GitHub connection
  by Switchboard connection ID or URL-safe name. Pocket uses Switchboard's
  [raw HTTP proxy](https://github.com/tader/switchboard#calling-services) with the
  deployment-controlled `POCKET_STORE_SWITCHBOARD_URL`. Use HTTPS, or HTTP to
  a literal loopback address for a broker on the same host. The admin UI's
  Switchboard destination is independent. Inject a Switchboard API token
  scoped to that connection as `POCKET_STORE_SWITCHBOARD_TOKEN`. Use a GitHub
  fine-grained credential on the connection with
  **Contents: read** for only the distribution repositories
  `tader/pocket-office-launcher`, `tader/pocket-office-freecell`, and
  `tader/pocket-office-chat` when distributing Chat.
- Alternatively inject `POCKET_STORE_GITHUB_TOKEN` through the server's secret
  environment with the same GitHub permissions. Switchboard takes precedence
  when its connection is configured. A broker failure uses the cache and retry
  policy, so it does not switch credentials or consume an additional quota.

Keep these credentials on the server. Android uses only its existing Office
device credential. Unconfigured Android clients and clients bound to an older
server can read the public catalog directly.
