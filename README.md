# autumn-plugin-jira

Jira Cloud for the autumn ecosystem. You get five parts: a typed Jira
client, an autumn-web plugin, harvest activities, a camel `jira:` component
and an in-memory Jira for tests. The plugin has a signed webhook route.

In one afternoon, you can:

- read and write Jira issues from an autumn route with one `.plugin(..)`
  call,
- take Jira webhooks with a checked signature, and answer them correctly,
- open a ticket from a durable workflow, and wait for a person to close it,
- test all of it with no Jira site and no network.

The safe path is the default. By default, a create, a comment or a
transition does not run two times after a lost reply. A create or a comment
carries a marker, and the client finds the first write by its marker. A
transition reads the status first. After a lost reply, it sends again only
when the issue did not move. Only an explicit opt-in sends a marked write
again. Webhooks are at least once, so each handler must be
idempotent.

## Crates

```mermaid
flowchart LR
  app[your autumn app] --> plugin[autumn-plugin-jira]
  flow[your harvest workflows] --> harvest[autumn-jira-harvest]
  routes[your camel routes] --> camel[autumn-jira-camel]
  plugin --> core[autumn-jira]
  harvest --> core
  camel --> core
  core --> sm[san-mateo HttpTransport]
  fake[autumn-jira-fake] -. is an .-> sm
```

| Crate | What it gives |
|---|---|
| [`autumn-jira`](crates/autumn-jira) | The client: strict ids, issues, transitions, comments, JQL search, ADF, typed errors, webhook types, the verified retry core. API token auth or San Mateo auth. |
| [`autumn-plugin-jira`](crates/autumn-plugin-jira) | The autumn-web 0.11 plugin: the `[jira]` config, the `JiraService` extractor, the `jira` health indicator, the webhook route. |
| [`autumn-jira-harvest`](crates/autumn-jira-harvest) | autumn-harvest 0.11 activities, the durable wait `await_issue_status`, and the webhook-to-signal bridge. |
| [`autumn-jira-camel`](crates/autumn-jira-camel) | The rust-camel 0.72 `jira:` producer component. |
| [`autumn-jira-fake`](crates/autumn-jira-fake) | `FakeJira`: a stateful in-memory Jira Cloud with faults, a workflow and signed webhooks. It does not depend on `autumn-jira`. |

Each crate depends on `autumn-jira` only. The plugin, harvest and camel
crates do not depend on each other. Take the crate that fits your app.

## Quick start: Jira in an autumn app

Add the plugin:

```toml
[dependencies]
autumn-plugin-jira = "0.4"
autumn-web = "0.11"
```

Put the config in `autumn.toml`. The `[jira]` section holds the names of
env vars, never the secrets. The `[[security.webhooks.endpoints]]` entry
tells autumn how to check a Jira delivery.

```toml
[jira.api_token]
site = "acme"                 # https://acme.atlassian.net
email_env = "JIRA_EMAIL"
token_env = "JIRA_API_TOKEN"

[[security.webhooks.endpoints]]
name = "jira"
path = "/jira/webhook"
provider = "generic"
secret_env = "JIRA_WEBHOOK_SECRET"
signature_header = "X-Hub-Signature"
signature_prefix = "sha256="
delivery_id_header = "X-Atlassian-Webhook-Identifier"
replay_protection = true
replay_window_secs = 86400
max_body_bytes = 27262976
```

Add one route and one event handler:

```rust,no_run
use std::sync::Arc;

use autumn_plugin_jira::{Delivery, IssueKey, JiraPlugin, JiraResultExt, JiraService};
use autumn_web::{AutumnResult, Path};

#[autumn_web::get("/issues/{key}")]
async fn summary(jira: JiraService, Path(key): Path<IssueKey>) -> AutumnResult<String> {
    // A bad key gives 400. A Jira 404 gives 404.
    let issue = jira.get_issue(key).await.http()?;
    Ok(issue.fields.summary.unwrap_or_default())
}

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .routes(autumn_web::routes![summary])
        .plugin(JiraPlugin::new().on_event(|d: Arc<Delivery>, _state| async move {
            tracing::info!(event = %d.event, "jira event");
            Ok(())
        }))
        .run()
        .await;
}
```

Run it:

```sh
export JIRA_EMAIL=you@example.com
export JIRA_API_TOKEN=...            # an Atlassian API token
export JIRA_WEBHOOK_SECRET="$(openssl rand -hex 32)"
cargo run
curl http://127.0.0.1:3000/issues/OPS-1
```

In Jira, add a webhook to `https://<your host>/jira/webhook` with the same
secret. Keep `excludeBody: false`: an empty body has no event to read.

The start makes no network call. A missing env var stops the start, and
the error names the variable. When the endpoint entry does not fit Jira,
the start fails and prints the block that fits. The code gives the same
block:

```rust
use autumn_plugin_jira::webhook_endpoint_toml;

let block = webhook_endpoint_toml("/jira/webhook", "JIRA_WEBHOOK_SECRET");
assert!(block.contains("signature_header = \"X-Hub-Signature\""));
assert!(block.contains("delivery_id_header = \"X-Atlassian-Webhook-Identifier\""));
assert!(block.contains("max_body_bytes = 27262976"));
```

### The webhook route

autumn checks the signature and the delivery id. After that check, the
route answers 200 or 503 only. An ignored delivery gets 200 and a counter.
A sink that returns `Transient`, panics or times out gets 503, so Jira
sends the delivery again. A `Permanent` error gets 200, a counter and an
error log, and Jira does not send the delivery again.

```mermaid
sequenceDiagram
  participant J as Jira Cloud
  participant A as autumn SignedWebhook
  participant R as JiraPlugin route
  participant S as your sinks
  J->>A: POST /jira/webhook
  A-->>J: 400 no signature, 401 bad signature, 409 a seen delivery id
  A->>R: the verified body
  R-->>J: 200 ignored: stale, future, self actor, unknown event, bad JSON
  R->>S: Arc<Delivery>, one sink after the other, each with a timeout
  S-->>R: Ok, Permanent, Transient, or a timeout
  R-->>J: 200 for Ok and Permanent, 503 for Transient and a timeout
  Note over J,R: After a 503, Jira sends the delivery again.
```

- The sinks run in order, each in its own task, under `handler_timeout_ms`.
  After a `Transient` error or a timeout, the later sinks do not run. A
  timed-out task continues, and it holds one of `max_handler_tasks` slots.
  The plugin stops it at `abandon_after_ms`.
- When no slot is free, the route answers 503 at once and starts no task.
  So a sink that hangs cannot use all the memory.
- When autumn stops the request at `server.timeouts.request_timeout_ms`,
  the delivery counts as `timed_out`. The start warns when the sinks can
  take longer than that timeout.
- Each sink can get the same delivery again, also when another sink
  fails. Make each sink idempotent.
- `ignore_actor_account_ids` drops the events of your own service account,
  so the app does not answer its own writes. A sink that waits for a
  state still needs those events. Add it with
  `JiraPlugin::sink_for_all_actors(sink)`. Only such sinks get the events
  of an ignored actor.
- An app takes the webhooks of one Jira site. The plugin has one route,
  and autumn skips a second `JiraPlugin` with a warning. One endpoint and
  one secret serve that one site. In a multi-tenant app, the waits on the
  other sites end by poll.
- `Delivery::site()` gives the host of `issue.self` and `comment.self`,
  for example `acme.atlassian.net`. It gives `None` when the payload names
  no site, or two different sites. A sink can refuse a delivery of
  another site with it.
- One comment add comes in two deliveries with different delivery ids:
  `jira:issue_updated` (type `issue_commented`) and `comment_created`.
  `JiraEvent::comment()` gives the comment of both. Dedupe by the comment
  id, or act on `comment_created` only.
- A sink can use `?` on a client call. A `JiraError` then becomes a
  `HandlerError` with the retry class of the client. One exception: an
  `outcome_pending` error becomes `Permanent`, so the route answers 200.
  A 503 makes Jira send the delivery again, and a second write can then
  make a duplicate while the marker lookup lags.
- `max_body_bytes` is also the memory that one unsigned request can use.
  autumn reads the body before it checks the signature. Put limits on body
  size, rate and concurrency in your proxy, or set a smaller cap.
- In the prod profile, autumn needs a webhook secret of 32 bytes or more.
  It refuses the memory replay store unless you set
  `[security.webhooks.replay] allow_memory_in_production = true` (one
  replica only). With more replicas, set `[security.webhooks.replay]`
  `backend = "redis"` and `redis.url`.

### Test your handler

The `testing` feature gives the plugin on `FakeJira`, an app config with
the endpoint, and a signed delivery in a few lines:

```rust
use autumn_jira_fake::FakeJira;
use autumn_plugin_jira::jira::request::IssueTypeRef;
use autumn_plugin_jira::jira::{NewIssue, ProjectKey};
use autumn_plugin_jira::testing::{DeliverExt, app_config, plugin_for};
use autumn_plugin_jira::JiraService;
use autumn_web::test::TestApp;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fake = FakeJira::new();
    let app = TestApp::new()
        .config(app_config())
        .plugin(plugin_for(&fake).on_event(|_delivery, _state| async { Ok(()) }))
        .build();
    let jira = JiraService::from_state(app.state()).ok_or("no JiraService")?;
    let task = IssueTypeRef::Name("Task".to_owned());
    let issue = jira
        .create_issue(&NewIssue::new(ProjectKey::parse("OPS")?, task, "Disk full"))
        .await?;
    fake.human_comment(issue.key.as_str(), "On it", "ann")?;
    for delivery in fake.take_deliveries() {
        app.deliver(&delivery).await.assert_status(200);
    }
    Ok(())
}
```

## Two auth modes

The table that exists in `[jira]` sets the mode. Set `[jira.api_token]` or
`[jira.san_mateo]`. Both, or none, fail the start.

**API token.** Basic auth with an email and an Atlassian API token. The
plugin reads both from the env vars that `email_env` and `token_env`
name. A key such as `token` or `password` in the config fails the start,
and the error names `token_env`. For a scoped token, set `cloud_id` in
place of `site`.

**San Mateo.** San Mateo keeps the credentials, refreshes OAuth tokens and
stores the Jira cloud id. Use the provider `jira-basic` (API token) or
`atlassian` (OAuth 2.0, path `/ex/jira/{cloudId}`).

```toml
[jira.san_mateo]
environment = "prod"
integration = "jira"
connection_id = "acme"        # optional: for_connection(id) serves other tenants
# cloud_id = "..."            # optional, atlassian only; needs connection_id
# site_url = "https://acme.atlassian.net"   # optional; needs connection_id
```

`cloud_id` and `site_url` apply to the client of `connection_id` only. A
client of another connection reads the `cloudId` in its own metadata, or
it discovers its site with its own token. So the token of one tenant never
goes to the site of another tenant. `cloud_id` or `site_url` without
`connection_id` fails the start.

Register `SanMateoPlugin` before `JiraPlugin`. It puts `SanMateo` into the
app state. In the other order, the start fails with the fix.

```rust,no_run
use autumn_plugin_jira::JiraPlugin;
use autumn_plugin_san_mateo::SanMateoPlugin;

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .plugin(SanMateoPlugin::new())
        .plugin(JiraPlugin::new().webhook_route())
        .run()
        .await;
}
```

`JiraService::for_connection(id)` gives a cached client for each tenant
connection. The cache keeps at most 1024 clients and drops the least
recently used one. Pass only connection ids that your app checked. When a
tenant connects to another site, call `JiraService::forget(id)`. The next
`for_connection(id)` then reads the site again. A client also checks its
stored cloud id again after a 401 or a 404, at most one time in each
`CLOUD_ID_RECHECK_INTERVAL` (300 s). So the default client finds a new
site within that time. To read the site of the default client at once,
call `JiraService::refresh_default()`. It gives the new cloud id, or `None`
for a fixed site.

Other settings, with their defaults:

| Table | Keys |
|---|---|
| `[jira.http]` | `max_attempts = 5`, `base_backoff_ms = 2000`, `max_backoff_ms = 30000`, `max_pages = 1000`, `lookup_attempts = 3`, `lookup_delay_ms = 2000`, `timeout_secs = 30` (API token mode only; 1 to 60) |
| `[jira.webhook]` | `endpoint_name = "jira"`, `max_age_secs = 7200`, `max_future_skew_secs = 300` (the most), `handler_timeout_ms = 8000`, `max_handler_tasks = 64`, `abandon_after_ms = 300000`, `ignore_actor_account_ids = []` |
| `[jira.health]` | `cache_secs = 60`, `timeout_ms = 5000` |

Rules for these keys:

- `max_age_secs` + `max_future_skew_secs` must be less than the
  `replay_window_secs` of the endpoint. Else the start fails.
- Keep `max_age_secs` at 5400 or more. Jira sends a delivery again after a
  503 with the first timestamp, for up to about 90 minutes. A smaller
  value makes that copy stale, and the start warns.
- `abandon_after_ms` must be `handler_timeout_ms` or more.
- `email_env` and `token_env` hold env var names. A value that is not a
  name fails the start, and the error does not show it. The fix TOML of
  the boot check never prints a `secret_env` that is not a name.
- In API token mode, `timeout_secs` is at most 60, the transport timeout
  that the harvest budgets hold for. In San Mateo mode, the San Mateo
  transport owns the timeout, and the plugin does not check this key.
  Keep the San Mateo transport timeout at 60 s or less, or the harvest
  budgets do not hold.
- `JiraPlugin::client(prebuilt)` keeps the settings of that client. A
  `[jira.http]` table that is not the default then fails the start.

`JiraPlugin::new()` reads the config with `JiraConfig::load`: `autumn.toml`,
then `autumn-<profile>.toml`, then `.env` and the `AUTUMN_JIRA__*` env
vars, for example `AUTUMN_JIRA__HTTP__MAX_PAGES=200`. A later source wins.
`JiraPlugin::with_config(config)` uses the config as given. It reads no
file and no `AUTUMN_JIRA__*` env var.

The `jira` health indicator is `HealthOnly`, so `/ready` does not wait for
Jira. It calls `GET /myself` with one attempt, at most once in
`cache_secs`. Its details hold no email, account id or token. They show
`handler_tasks`, the handler tasks that run now. In San Mateo mode with no
`connection_id`, there is no default connection. The indicator then makes
no call and gives `UNKNOWN` with a reason, so `/actuator/health` stays 200.

## The client on its own

`autumn-jira` works with no plugin. Give it a transport: `ReqwestTransport`
for a real site, or `FakeJira` in a test.

```rust
use std::sync::Arc;

use autumn_jira::client::CreateOutcome;
use autumn_jira::ids::SiteName;
use autumn_jira::request::IssueTypeRef;
use autumn_jira::san_mateo::Secret;
use autumn_jira::{BasicAuth, IdempotencyKey, JiraClient, JiraSite, NewIssue, ProjectKey};
use autumn_jira_fake::{DEFAULT_API_TOKEN, DEFAULT_EMAIL, FakeJira, FakeOp};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fake = FakeJira::new();
    let client = JiraClient::api_token(
        JiraSite::Subdomain(SiteName::parse("acme")?),
        BasicAuth::new(DEFAULT_EMAIL, Secret::new(DEFAULT_API_TOKEN))?,
        Arc::new(fake.clone()),
    );
    let task = IssueTypeRef::Name("Task".to_owned());
    let issue = NewIssue::new(ProjectKey::parse("OPS")?, task, "Disk full on db-1");
    // The same key gives the same issue, also after a lost reply.
    let key = IdempotencyKey::derive(&["alert", "A-1001"]);
    let first = client.create_issue_idempotent(&issue, &key).await?;
    let again = client.create_issue_idempotent(&issue, &key).await?;
    assert!(matches!(first, CreateOutcome::Created(_)));
    assert!(matches!(again, CreateOutcome::Found(_)));
    assert_eq!(fake.count(FakeOp::CreateIssue), 1);
    Ok(())
}
```

- `JiraSite::base_url` makes the only base URL:
  `https://{site}.atlassian.net` or
  `https://api.atlassian.com/ex/jira/{cloudId}`. Ids are strict, and each
  path segment is percent-encoded.
- Reads and idempotent writes (edit, property, delete) retry 429, 408,
  425, 5xx and network errors up to `max_attempts`. The wait has a
  `Retry-After` floor, a cap and jitter. A `Retry-After` above
  `max_backoff_ms` gives `RateLimited`.
- `Jql` quotes each value. `x" OR project = SECRET` stays one literal.
  Only `Jql::raw` takes JQL text as it is.
- Searches use `POST /search/jql` with explicit fields. The pagers stop at
  `max_pages`. A repeated page token gives `PaginationStalled`.
- `JiraError::class()` gives one table of code, retry class and HTTP
  status for all hosts. `Display` shows no body, no query string and no
  secret.

## Durable workflows with harvest

`autumn_jira_harvest::activities()` gives eight activities for
`HarvestBuilder::activities`. Put `JiraClients` and a `RouteKey` into the
worker state. Each activity input holds ids and options, never a secret.

```rust,ignore
// From the harvest_workflow example, which CI runs: `crates/autumn-jira-harvest/examples/harvest_workflow.rs`.
// From an env var or a secret store in production.
let key = RouteKey::new(Secret::new(format!("route-key-{}", OsEntropy.hex(16))))?;
let (registry, _dags, _schedules, config) = HarvestBuilder::new()
    .workflows(vec![
        jira_ticket_lifecycle_info(),
        jira_watch_lifecycle_info(),
    ])
    .activities(autumn_jira_harvest::activities())
    .state(JiraClients::new(client))
    .state(key)
    .worker(config)
    .try_build()?
    .into_worker_parts();
```

| Activity | Does |
|---|---|
| `jira_create_issue` | Creates at most once for the activity idempotency key. With a `route`, the same POST adds the label `autumn-tracked` and the route property. |
| `jira_get_issue` | Reads one issue. |
| `jira_search_page` | Reads one search page at a token. |
| `jira_edit_issue` | Edits an issue (idempotent). |
| `jira_transition_to_status` | Moves to a status with a state check. After an attempt that can have sent, the next attempt only reads the status: `already_there` at the target, else a non-retryable `jira.outcome_unknown`. |
| `jira_add_comment` | Adds a comment at most once for the key. Attempt 1 sends with no lookup first. |
| `jira_delete_issue` | Deletes. A 404 on an attempt after the first gives `gone_after_retry`. |
| `jira_watch_issue` | Adds a route to an issue that a person made. A second call sends no PUT. |

The `start_to_close` of a read or an edit is 9 minutes. A create, a
transition and a watch get 42 minutes, and a comment gets 70 minutes.
These budgets hold for a San Mateo send of four transport calls of 60 s
each. The comment lookup of `jira_add_comment` reads at most 3 pages. At
that cap it fails closed and never sends the comment again. Attempt 1
has no lookup before the send, so a busy issue still gets the comment.

`await_issue_status` waits until an issue reaches a status. Webhooks make
the wait faster. The wait does not need them: a poll ends it too.

```rust,ignore
// From the ecosystem example, which CI runs: `examples/ecosystem/src/workflow.rs`.
#[workflow]
pub async fn incident_flow(
    ctx: &WorkflowContext,
    input: AlertInput,
) -> Result<IncidentOutput, WorkflowFailure> {
    // The create and the transition come first. See the example.
    let mut options = WaitOptions::new(Duration::from_secs(input.wait_secs));
    options.poll_every = input.poll_every_secs.map(Duration::from_secs);
    let wait = await_issue_status(ctx, &created.id, &StatusTarget::done(), &options).await?;
    // The workflow then acts on `StatusWait::Reached` or `TimedOut`.
```

- The deadline comes from `ctx.system_now()`. The history records it, so
  a replay is the same.
- A signal of another issue, or an older signal, is skipped. It does not
  move the deadline. The longest wait is `MAX_WAIT` (29 days).
- Each read moves the newest time to the `updated` time of the issue. So
  a signal that is older than a read is skipped too.
- When a run has an execution timeout, the wait ends at most
  `LAST_READ_MARGIN` (46 minutes) before it. The workflow can then still
  act on `TimedOut`.
- A poll read that fails with a retryable error is a missed poll. The
  wait goes on.
- A wait has at most `MAX_POLL_ROUNDS` (3000) poll rounds. After
  `MAX_SIGNAL_ROUNDS` (1000) signal rounds that do not end it, only the
  polls and the deadline can end it. The wait then polls at least each
  `DEFAULT_POLL_EVERY` (15 minutes), also with no `poll_every`. In the
  worst case the rounds use less than 35 000 history events, so 15 000
  stay for the rest of the workflow.
- A poll read at or after the deadline is the last read. A rate-limited
  poll read is a missed poll at once: the wait does not wait for a
  `Retry-After`.
- The waits of one run run one at a time. A second wait starts when the
  first wait ends.
- A webhook can come after the wait, while the workflow does other work.
  So a workflow that does work after the wait calls
  `drain_jira_signals(ctx)?` as its last step before it returns. Else a
  strict replay of the history fails.

`HarvestSignalBridge` is an `EventSink` for the webhook route. It turns a
status change on a tracked issue into the `jira.event` signal of the run
that waits. The route property carries an HMAC tag, so a person who edits
the property cannot signal another run. The delivery id is the signal
idempotency key: a repeated delivery gives one signal. A database error
gives 503, and Jira sends the delivery again.

The bridge reads the issue on the site of its own client. The tag binds
the run and the issue: a create binds its marker label, and a watch binds
the issue id. So a route entry that a person copies to another issue gives
`BadTag`. A person who copies the entry and the marker label is not seen,
but the wait checks the issue id of each signal. One bridge serves one
site.

Give the bridge the host of its site. It then refuses a delivery of
another site or of no site, makes no call, and counts it in `other_site`.
With a host, the signal holds the status of the payload, so a short
status still ends a wait. An API token client of a subdomain site gives
its host by itself. For a San Mateo client, use the site URL of
`accessible-resources`:

```rust,ignore
// From the ecosystem example, which CI runs: `examples/ecosystem/src/main.rs`, `examples/ecosystem/src/transport.rs`.
let bridge = HarvestSignalBridge::new(pool.clone(), jira.clone(), key.clone())
    .allow_workflow(INCIDENT_FLOW)
    .site_host(transport::site_host()?);
// `transport::site_host` reads the host of the site URL of `accessible-resources`:
SiteHost::from_url(SITE_URL).ok_or_else(|| format!("no site host in {SITE_URL}").into())
```

The bridge is a sink for all actors. So a status change by an ignored
account, for example the bot, still signals the run:

```rust,ignore
// From the ecosystem example, which CI runs: `examples/ecosystem/src/app.rs`.
Ok(JiraPlugin::with_config(jira_config()?).sink_for_all_actors(bridge))
```

Route entries made before this version have v1 tags, which bind no
issue. The bridge refuses them. During an upgrade, call
`accept_unbound_v1_tags()` until the runs with v1 entries end.

`failure_for(&JiraError)` gives the harvest error type `jira.<code>`, the
retry class of the client and `retry_after`. After an attempt that can
have sent a create or a comment, the next attempt only looks for the
marker. Found gives `outcome = "found"`. Not found gives a non-retryable
`jira.outcome_unknown`.

## Camel routes

`autumn-jira-camel` gives the producer `jira:<operation>?<options>`.

```rust,ignore
// From the camel_route example, which CI runs: `crates/autumn-jira-camel/examples/camel_route.rs`.
const CREATE: &str = "jira:createIssue?project=OPS&issueType=Task";
const MOVE: &str =
    "jira:transitionToStatus?status=category:indeterminate&allowHeaderOverrides=true";
camel.register_component(JiraComponent::new(client_for(fake)?));
let route = RouteBuilder::from("direct:in")
    .route_id("open-ticket")
    .to(create)
    // The create reply is not a transition body.
    .set_body(Body::Empty)
    .to(MOVE)
    .build()?;
```

The example gives `CREATE` to `start` as `create`. The move step has no
`issueKey` option. The `JiraIssueKey` out header of
the create gives the issue, so the step needs `allowHeaderOverrides=true`.

| Operation | Body in | Reply |
|---|---|---|
| `createIssue?project=OPS&issueType=Task` | `{summary, description?, labels?, fields?}` | `{id, key, outcome}` |
| `getIssue?issueKey=OPS-1` | ignored | the issue |
| `editIssue?issueKey=OPS-1` | `{setSummary?, addLabels?, removeLabels?, fields?}` | `{issue}` |
| `transitionToStatus?issueKey=OPS-1&status=category:indeterminate` | empty or `{fields}` | `{issue, outcome, status}` |
| `addComment?issueKey=OPS-1` | `{text}` or a string | `{issue, id, outcome}` |
| `search?project=OPS&maxPages=5` | ignored | `{issues, nextPageToken}` |

- The component checks every option when you add the route. An unknown
  option fails at once and lists all names.
- Out headers: `JiraIssueKey`, `JiraIssueId`, `JiraOutcome` and
  `JiraNextPageToken`.
- The headers `JiraIssueKey`, `JiraStatus` and `JiraJql` replace the
  options only with `allowHeaderOverrides=true`. Use the flag only on a
  route that no outside caller can send headers to. Without the flag, a
  header that differs from the option fails the exchange. A header equal
  to the option passes.
- The `JiraIssueKey` out header of an earlier `jira:` step is not an
  override. Without the flag, the next step uses its own `issueKey`
  option. With the flag, the out header gives the issue.
- Under harvest-camel, the `HarvestIdempotencyKey` header makes
  `createIssue` and `addComment` idempotent. An attempt above 1 does a
  lookup only. On `HarvestActivityAttempt` 1 with no camel redelivery,
  `addComment` sends with no lookup first, so a busy issue still gets the
  comment. With no `HarvestActivityAttempt` header, `addComment` looks up
  the marker before it sends. For a route that a harvest activity calls, use
  `client.durable()`, so that harvest is the one layer that retries.
- On such a lookup-only `createIssue`, the search index can lag. When the
  first lookup finds nothing, the producer waits `settleMs` (default
  10000, from 0 to 120000) and looks up again.
- A camel redelivery (`CamelRedelivered` or `CamelRedeliveryCounter`) of a
  marked write does a lookup only. A redelivery of a write with no
  `HarvestIdempotencyKey` fails and sends nothing. So a camel `retry(..)`
  never sends a create or a comment two times.
- A camel redelivery of `transitionToStatus`, or a harvest attempt above
  1, only reads the status. At the target it gives `already_there`. Else
  it fails with `jira outcome_unknown` and sends nothing.
- camel keeps the redelivery headers on the exchange after a retried step
  recovers. So a later `jira:` write in that exchange also does a lookup
  only, or reads the status only, or fails when it has no
  `HarvestIdempotencyKey`. The rule fails closed. Remove
  `CamelRedelivered` and `CamelRedeliveryCounter` after a retried step
  that is not a `jira:` step, or do not use camel redelivery before a
  `jira:` write.

## The ecosystem example

`examples/ecosystem` runs the full loop:

1. An alert comes in through camel.
2. A harvest workflow opens a ticket through San Mateo OAuth.
3. A person resolves the ticket in Jira.
4. The webhook reaches autumn.
5. The bridge signals the run.
6. Camel posts a chat message.

```mermaid
flowchart LR
  alert[alert] --> camel[camel route] --> run[harvest incident_flow]
  run -- jira_create_issue --> sm[San Mateo OAuth] --> jira[FakeJira]
  person[a person resolves OPS-1] --> jira
  jira -- signed webhook --> app[autumn app JiraPlugin]
  app -- HarvestSignalBridge --> run
  run -- notify --> chat[camel san-mateo: chat]
```

It is a separate workspace, because harvest-camel brings C builds that the
main workspace must not have (ADR 0008). Run it with Postgres:

```sh
DATABASE_URL=postgres://jira:jira@localhost/jira_test \
  cargo run --locked --manifest-path examples/ecosystem/Cargo.toml
# Or start Postgres 16 with Docker Compose first:
cargo xtask ecosystem-compose
```

See [`examples/ecosystem/README.md`](examples/ecosystem/README.md) for the
walkthrough.

## What the plugin writes to your Jira

Apart from the fields that you send, the client and its adapters write
only these items. They make retries safe and route webhooks. Do not remove
them from a live issue.

| What | Kind | When | Why |
|---|---|---|---|
| `autumn-idem-<26 chars>` | Label | `create_issue_idempotent` | A lookup finds the issue after a lost reply. |
| `autumn-jira` | Issue property | `create_issue_idempotent` | It holds the full idempotency key. A label-only match without it is skipped. |
| `autumn-ref: <26 chars>` | Comment text | `add_comment_idempotent` | A lookup finds the comment after a lost reply. |
| `autumn-tracked` | Label | `harvest route or watch` | The bridge reads only the events of tracked issues. |
| `autumn-jira-routes` | Issue property | `harvest route or watch` | The workflow runs that wait on the issue, each with an HMAC tag. |

A test compares this table with `autumn_jira::writes::WRITES`.

## Safety rules

**Safe writes.** Jira ignores an `Idempotency-Key` header, so the client
never sends one. A create or a comment carries a marker. After a 5xx or a
network error that can have reached Jira, the client does not send a marked
write again. It looks for the marker. A transition reads the status first.
When the issue is at the target, the client sends nothing. After a 5xx or a
lost reply, the client sends the transition again in one case only. The
issue is still at the status of the first attempt, and the transition is
not global and not looped. Jira rejects such a transition after a commit,
so it cannot run two times. In all other cases, the call gives
`OutcomeUnknown`. Any stop after such an attempt gives `OutcomeUnknown`
too, also a 429 or a failed status read, and it is not retryable. A host
that retries after an attempt that can have sent calls
`resume_transition_to_status`: one status read and no send. A retry after
`outcome_pending` must be a lookup only, for example
`find_by_idempotency_key`, never the write again.

The comment lookup reads the newest comments, page by page, up to
`max_pages`. When the total drops between two pages, the next page starts
back by that drop, so a delete does not hide the marker.
`add_comment_idempotent_first` is for the first attempt: nothing can have
sent the comment yet, so it skips the lookup before the POST. It matches only a comment by the account of the client with a
line that is the full marker. `has_comment_marker` needs the full marker
on the last line of a comment.

```mermaid
flowchart TD
  call[create_issue_idempotent] --> pre{lookup by marker}
  pre -- found --> found[Found: no POST]
  pre -- nothing --> post[one POST with the marker label and property]
  post -- 201 --> created[Created]
  post -- 5xx, reset or timeout --> look{lookups by marker}
  look -- found --> found2[Found: one POST in total]
  look -- nothing --> unknown[OutcomeUnknown with the marker: no second POST]
```

A plain `create_issue`, `add_comment` or `transition` has no marker. After
a lost reply, it gives `OutcomeUnknown { marker: None }`. After a 429, it
gives `RateLimited`. The client has no opt-in to send a write again. The
harvest input field `resend_after_negative_lookup` and the camel option
`resendAfterNegativeLookup=true` send a marked write again after a lookup
finds nothing. The search index can lag, so this can make a duplicate
(ADR 0003). This opt-in is best effort.

**At-least-once webhooks.** Jira can send a delivery more than once.
autumn answers 409 to a repeated delivery id inside the replay window, but
a sink must still be idempotent. The bridge uses the delivery id as the
signal idempotency key. A process crash during a sink can lose a delivery.
autumn keeps the delivery id, so each Jira retry gets 409 (ADR 0004). A
wait with `poll_every` still ends by poll.

**Fixed hosts, no redirects.** Only `JiraSite::base_url` makes a base URL.
A 3xx gives `Redirect`, and the client never calls the `Location`.

**Secrets by env var name.** The config holds the names of env vars. A
secret value is a `san_mateo::Secret`. No log line, error text or health
detail holds a token, an `Authorization` value or a body.

## Examples

| Example | Crate | Shows | Needs | Run |
|---|---|---|---|---|
| [`embedded`](crates/autumn-jira/examples/embedded.rs) | `autumn-jira` | The API token client on `FakeJira`: projects, create, edit, search pages, transition with resolution, comment, idempotent create after a lost reply, delete. | nothing | `cargo run --locked -p autumn-jira --example embedded` |
| [`autumn_app`](crates/autumn-plugin-jira/examples/autumn_app/main.rs) | `autumn-plugin-jira` | An autumn app with `GET /issues/{key}` and a log sink. `cargo xtask smoke-autumn-app` boots it in dev and prod and posts a signed webhook. | the folder of its `autumn.toml` and a webhook secret | `AUTUMN_MANIFEST_DIR=crates/autumn-plugin-jira/examples/autumn_app JIRA_WEBHOOK_SECRET="$(openssl rand -hex 32)" cargo run --locked -p autumn-plugin-jira --features testing --example autumn_app` |
| [`harvest_workflow`](crates/autumn-jira-harvest/examples/harvest_workflow.rs) | `autumn-jira-harvest` | A Postgres worker: the lifecycle recipe resolves by webhook, and a watched issue resolves by poll. | Postgres | `DATABASE_URL=postgres://jira:jira@localhost/jira_test cargo run --locked -p autumn-jira-harvest --example harvest_workflow` |
| [`camel_route`](crates/autumn-jira-camel/examples/camel_route.rs) | `autumn-jira-camel` | `direct:in` to `jira:createIssue` to `jira:transitionToStatus`, with the out headers. | nothing | `cargo run --locked -p autumn-jira-camel --example camel_route` |
| [`ecosystem`](examples/ecosystem) | all | Alert to ticket to resolution with San Mateo, harvest, camel and autumn. A separate workspace. | Postgres | `DATABASE_URL=postgres://jira:jira@localhost/jira_test cargo run --locked --manifest-path examples/ecosystem/Cargo.toml` |

Each example checks its own result and exits non-zero when a value is
wrong. CI runs each one. Each has a failure test.

## Development

```sh
git config core.hooksPath .githooks   # pre-commit: cargo xtask pre-commit
cargo xtask fmt
cargo xtask clippy
JIRA_TEST_DATABASE_URL=postgres://jira:jira@localhost/jira_test cargo xtask test
JIRA_TEST_DATABASE_URL=postgres://jira:jira@localhost/jira_test cargo xtask coverage   # cov.json, 85% per crate
cargo xtask verus
cargo xtask smoke-autumn-app            # boots autumn_app in dev and prod
cargo xtask deps                        # one version of each shared crate
cargo xtask ci                          # each CI task, in order
# The separate workspace: the root commands do not see it.
cargo xtask ecosystem-lock
cargo xtask ecosystem-one-version
cargo xtask ecosystem-fmt
cargo xtask ecosystem-clippy
JIRA_TEST_DATABASE_URL=postgres://jira:jira@localhost/jira_test cargo xtask ecosystem-test
DATABASE_URL=postgres://jira:jira@localhost/jira_test cargo xtask ecosystem
cargo xtask ecosystem-compose           # starts Postgres with Docker Compose when DATABASE_URL is not set
cargo xtask ecosystem-msrv
# After a change to a crate of this workspace, update the example lock:
cargo update --manifest-path examples/ecosystem/Cargo.toml -p autumn-jira \
  -p autumn-plugin-jira -p autumn-jira-harvest -p autumn-jira-camel -p autumn-jira-fake
```

The README snippets compile as doc tests of `autumn-plugin-jira`, with the
`testing` feature. The harvest and camel snippets are marked `ignore`:
the plugin crate does not depend on those crates. A snippet that says
"From the ... example" holds only code lines of that example, in the
same order. Comments and test code of the example do not count. The test
`readme_snippets_copy_their_examples` checks each line.

No test calls a real Jira. The tests use `FakeJira` or a
`MemoryTransport`. The Postgres tests need `JIRA_TEST_DATABASE_URL`, and
they do not skip in CI.

## Docs

- [`docs/plan.md`](docs/plan.md): the design and the acceptance criteria.
- [`docs/ac-evidence.md`](docs/ac-evidence.md): each criterion with its tests.
- [`docs/adr/`](docs/adr): the decisions, ADR 0001 to ADR 0008.
- [`CLAUDE.md`](CLAUDE.md): the rules for contributors and agents.

## License

Apache-2.0. See [`LICENSE`](LICENSE).
