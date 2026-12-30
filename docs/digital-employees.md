# Digital employees

A digital employee is an account in your app that a model works through. An admin creates
it, gives it roles and a manager, and hands it work. It does that work with the same tools
an AI client gets over MCP, so every rule in the contract applies to it exactly as it does
to a person: roles, required fields, lifecycle moves, approvals and the audit log.

It runs on a Basewright server you host yourself (the native server) and on
[Cloudflare](deploy-cloudflare-worker.md#digital-employees), where the model is reached with an API
key only and there are no practice runs.

## The parts

| Part | What it is |
| --- | --- |
| Model provider | Where the thinking runs: a model API, Claude Code or Codex. Admins add these. |
| Employee | An account nobody can sign in to, with a job title, an optional personal name, roles, a manager and instructions. |
| Task | One piece of work handed over by a person. |
| Job | Work that starts by itself: when a record is added or changed, or on a schedule. |
| Question | The employee asks its manager and waits. The answer continues the task. |
| Memory rows include `from_chat` for facts saved in your own chat. | Short facts it reads before every task: answers, feedback and its own notes. |
| Skill | Instructions it opens when a task needs them, such as how to write a quote. A skill is a record of the app. |

Everything is under **Account → Digital employees**. Admins see all of it. A manager who is
not an admin sees their own employees, hands over tasks, answers questions, gives feedback
and edits memory.

## Naming in the workspace

Use [`app.labels`](spec.md#42-top-level) to choose what the workspace calls digital employees.

```yaml
app:
  labels: { employee: workspace assistant, employees: Workspace assistants }
```

With these labels, the menu shows **Workspace assistants** and the add button says **Add workspace assistant**.
Each label is optional. The workspace uses **Digital employee** and **Digital employees**
as the localized defaults. Use single-line text of at most 40 characters with at least
one non-whitespace character. The workspace displays custom labels as written.

## Model providers

Admins manage **Model providers**, the **Training judge** and **Skills** under
**Settings → AI models**.

A provider has one of three modes.

| Mode | Who runs the loop | What you need |
| --- | --- | --- |
| API | Basewright calls the model and runs every step itself. | An API key. Service is **Anthropic** (Messages API) or **OpenAI-compatible** (chat completions: OpenAI, Azure OpenAI, Gemini, DeepSeek, OpenRouter, Ollama and others). |
| Claude Code | Basewright starts `claude -p` on the server for each task. | The `claude` command installed on the server, signed in there or with an API key saved on the provider. |
| Codex | Basewright starts `codex exec` on the server for each task. | The `codex` command installed on the server, with an API key saved on the provider or a sign-in in that provider's folder. |

Both command-line modes can resume live chats and use Basewright's MCP tools with a
token that stops working when the task ends, pauses or is stopped. Claude Code runs
with built-in tools, user settings, hooks, slash commands and Chrome disabled.
Codex runs in a read-only sandbox with shell access, web search, apps, plugins, hooks,
user configuration, rules and project instructions disabled.

For an API provider:

- The address defaults to the service's own. Set it for a compatible service or a local
  model. It must be `https`; `http` is accepted only for this machine or a private network.
- The key is kept in a private file in the data directory (`agents/`), never in the
  database. On Cloudflare it is kept in the database, encrypted. It is never returned by the
  API and is removed from error messages.
- Prices (US dollars per million tokens) are used for the monthly budget when the provider
  does not report a cost.

### Your own ChatGPT plan

The person who runs the server can let people use their own ChatGPT plan, with OpenAI's
[Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source). Set
`BASEWRIGHT_CHATGPT_SIGNIN=1` and restart. Each admin and each manager of an employee then finds a
**ChatGPT** card under **Settings**:

1. Choose **Sign in with ChatGPT** and sign in on the page that opens.
2. OpenAI then sends the browser to an address on your own computer (`http://127.0.0.1:1455/…`). That page
   does not load, because nothing answers there. Copy its address and paste it in Basewright.
3. Choose the model.

From then on, chats that you start run on your plan, while the employee's provider stays as it is. The
employee needs a provider with mode **API**. Tasks you hand over run in the background, so they use your plan
only after you tick that box too. Jobs, and chats and tasks of other people, never use it. If your plan reaches
its limit or the sign-in ends, the chat says so; it does not switch to the app's API key by itself.

- The sign-in is kept like an API key: in the private folder of the server, or encrypted on Cloudflare. It is
  not in an exported app.
- OpenAI allows this for a server that its user runs. A paid app or one hosted for others needs
  [OpenAI's approval](https://openai.com/form/sign-in-with-chatgpt-interest/) first, so leave the setting off there.

For an API provider, **Check** sends one small request and says whether the provider
answered. For Claude Code in the server sandbox, **Check** verifies the CLI version and sends one
small prompt in a private temporary folder with tools and MCP servers disabled. This
uses the saved API key when present and can incur a small model charge. Basewright keeps
the last model ID reported by the CLI across server restarts. A failed probe leaves the
previous detection in place and reports that the default model could not be read.
Changing the provider's mode or deleting it clears the detection.

When editing a saved provider or configuring an employee, pick a model from the dropdown
or type any model ID. For a new provider, type the model ID. The employee's model can be
left blank to use the provider's default. The Model field shows the provider's configured
model, or the last detected Claude Code model if the provider has no configured model.
Changing the employee's provider reloads its suggestions and default. You can still type
an ID if the model list is unavailable.

Basewright loads API model suggestions from the saved provider settings and caches them for
10 minutes. Saving or deleting a provider clears its cache. Claude Code offers the built-in
suggestions `claude-opus-5-5`, `claude-sonnet-5-5` and `claude-haiku-5-5`. Codex accepts
typed IDs. Both command-line modes use `source: "none"`.

**Supports thinking settings** lets the administrator disable effort controls for a
provider endpoint or CLI that does not accept them. The employee's **Thinking effort**
defaults to the provider setting. Choose **Off**, **Low**, **Medium** or **High** to
override it. A chat message can override the employee's setting for its reply.
**Off** and **Provider default** both omit the effort parameter on the provider
request. Claude 4.6 and later receive adaptive thinking with that effort level. Claude 4.5
and older receive extended thinking with a budget of 2,000, 8,000 or 24,000 tokens. OpenAI-compatible APIs receive `reasoning_effort`. Claude Code receives
`--effort` and Codex receives `-c model_reasoning_effort=<level>`.

The commands are found on the server's `PATH`. To point at another location, set
`BASEWRIGHT_CLAUDE_BIN` or `BASEWRIGHT_CODEX_BIN` before starting Basewright. The path is never
taken from a request.

### Where a command-line provider runs

When you add a Claude Code or Codex provider, Basewright checks whether Docker
is running on the server. If Docker is available, Basewright prepares the CLI
image if needed, saves the provider with container isolation, and opens **Sign in**.
Image preparation usually takes 1–2 minutes. You can also install or rebuild the
image for your Basewright version on the server with `basewright cli-image build`.

If Docker is unavailable or image preparation fails, Basewright asks you to
approve **Use this server's login** before saving a sandbox provider. Approving
allows the CLI to use the login available to the account running Basewright.
Basewright records the approval in the audit log and requires it for both live
tasks and practice. Providers already using a sandbox when you upgrade are
treated as approved.

The provider list shows where each CLI runs and whether a container is signed
in. Use **Move to a container** when Docker is available to switch a sandbox
provider and open sign-in. When Docker is down, a container provider shows
**Docker is not running**. Choose **Use this server's login** and confirm to
switch it to a sandbox. You can also change **Where it runs** when editing a
provider. Switching to a sandbox always asks for approval.

#### Server sandbox

On macOS, each Claude Code or Codex process starts in its own `sandbox-exec`
profile. This includes live tasks, practice, CLI version checks and the Claude
default-model probe. The CLI can write within its run directory, which also holds
its temporary files, and the sign-in paths described below. It can call the local
Basewright server over loopback. For external connections, a per-process loopback
proxy accepts HTTPS tunnels on port 443 to a fixed list of the provider's hosts.

- Codex uses `<data dir>/agents/cli/<provider>/codex`. Without a saved API key,
  run the `CODEX_HOME=… codex login` command shown in the provider list on the
  server as the user running Basewright.
- Claude Code with a saved API key uses `<data dir>/agents/cli/<provider>/claude`.
  Without a key, it uses this server's Claude Code sign-in. The macOS profile
  allows access to the Keychain and the Claude config and state paths needed for
  that sign-in and the current run.

Both private sign-in folders are created with mode `0700` on Unix. If the macOS
sandbox is unavailable or its profile cannot be built, the CLI launch fails.
Set `BASEWRIGHT_CLI_SANDBOX=off` in the server environment to roll back the macOS
wrapper. On other platforms and with the wrapper off, Basewright uses the CLI
lockdown flags and clean environment. The proxy still runs, and the operating
system does not enforce its use.

#### Container

Keep Docker running on the Basewright server. **Check** verifies that the image
is installed and that the CLI reports its version. It then starts the container a
task gets, and tries to write in its folders and to reach Basewright and the
filtering proxy.

Each task gets a container with a read-only root filesystem, a writable run
folder, temporary space and its provider's sign-in folder. Its private Docker
network reaches Basewright's MCP endpoint and the provider's approved HTTPS
hosts through a relay and the server's filtering proxy.

With Docker Engine on Linux, the container runs with the user and group numbers of
the account that runs Basewright, so run Basewright as an ordinary user that may
use Docker. The relay reaches the server through private Unix sockets, and nothing
extra listens on the network. A server run by root gives the container root's
number, without any of root's capabilities. If the system blocks containers from
opening those sockets, as SELinux can, **Check** says that the container cannot
reach the server.

On a Unix server, choose **Sign in** on the saved provider. For Codex, open the
sign-in page and enter the code shown in Basewright. For Claude Code, open the sign-in page and
paste the code it shows into Basewright. Sign-in attempts expire after 15 minutes.
The provider shows **Signed in** once its credentials are saved. Signing in to
Claude Code replaces any previously saved API key for that provider.

## Creating an employee

Only an admin signed in on the screen can create one (the same rule as adding a person).

- **Name** is an optional personal name. When supplied, it appears first, with the
  **Job title** shown alongside it. With no name, the job title remains the main label.
- **Account id** is suggested from the personal name, or from the job title when the name
  is blank. Choose **Edit** to set the ID before saving. Later changes to the personal
  name or job title leave the account ID and existing assignments intact.
- **Roles** decide what it can read and change. Give it the narrowest roles that do the job.
- **Manager** is the person it asks, and who is told when a task fails.
- **Reads from** can include several configured mailboxes. With none chosen, its roles
  decide which mail it sees.
- **Instructions** describe the job. **Always ask first** lists what it must check with its
  manager before doing.
- **Tools** can be narrowed further. It always keeps `ask_manager`, `remember`, `forget`
  and `load_skill`. A tool you take away is refused at once. In a chat, a tool you add
  is there from the next message.
- **Steps per task** (default 20, at most 100), **tokens per month** and **budget per
  month** are enforced by the engine. When a limit is reached the task stops and the
  manager is told.

An employee's account appears in People marked as a digital employee. Its password,
roles and removal are managed from the Digital employees page.

## Reading and drafting mail

For a mail-sourced entity with a field mapped as `{ type: text, from: mailboxes }`,
an employee can read a record if any assigned address appears in the record's
comma-separated mailbox list and its roles allow the read. Matching ignores ASCII
case and surrounding whitespace. Lists, search, related sections, summaries, views
and MCP use the same restriction. Out-of-scope reads return `not_found`.

A signed-in admin can set `"mailboxes": ["support@example.test", "billing@example.test"]`
on `PUT /api/v1/agents/employees/<name>`. Addresses are trimmed, lowercased and
deduplicated in order. Use `null` or `[]` to clear the list. Sending `mailbox` alone
replaces the list with one address or clears it with `null`. If you send both fields,
the first address must agree or both must be empty. Omit both to keep the assignment.

In rules, `user.mailboxes` is the ordered list of addresses or `[]`.
`user.mailbox` is the first address or `null`.

To require an employee's draft to use the profile for its sending address, add
the following condition to the draft role's create and update rules. `profile`
is a reference to the sender profile and `mailbox` is its stored email field.

```yaml
where: "coalesce(user.send_from, user.mailbox) == null || lower(profile.mailbox) == lower(coalesce(user.send_from, user.mailbox))"
```

This rule falls back to the first read mailbox and allows any profile when both
addresses are unset. `user.send_from` and `user.mailbox` follow the current caller,
including an employee using an API key. The outgoing entity’s send move controls delivery.

## Email accounts

An admin can open **Email and WhatsApp** on the employee page and choose **Set up
email** or **Edit**. On a phone, open **Setup** first. Turn on **Can send and receive
email**, choose a **Sends as** address, and set the approval mode. Set **Reads from**
to **None** for a send-only account. **When email arrives** requires a read mailbox
and can start one of the employee’s jobs. The trigger appears in **Schedule**. For
Microsoft 365, the outgoing mail entity needs a shared sending sign-in with the
sending address in its allowed **Send from** list. Microsoft 365 checks the signed-in
account’s Send As rights when it receives the send request.

The employee creates a draft and moves it to the outgoing entity’s submission state.
That state needs a contract move to send the email. If review is needed, the manager
gets a notification and can approve on screen if the contract allows the move. The
contract can also allow other signed-in people to approve. A draft tied to an old
sending address or written before the email account was enabled needs to be drafted again.
If an already queued send loses permission, the outgoing record shows the send
failure and the manager is notified.

| Approval setting | When Basewright can send automatically |
| --- | --- |
| `manager` | Every draft waits for review. |
| `known_threads` | A reply has a stored incoming message in that thread addressed to the employee’s sending address or any read mailbox, from someone outside all those addresses, and evidence for each recipient. Recognized dates and times can go out automatically. Other numbers, wording about prices, discounts, currencies or percentages, and attachments require review. Recipients configured in **Always CC** can be added to these replies. |
| `auto` | The employee is below its daily cap. |

Both `known_threads` and `auto` use the same daily cap. Once the limit is
reached, drafts wait for on-screen approval. Sends approved on screen can go out
at the limit. All successful employee sends count towards the cap, including
approved sends. An uncertain send reserves a slot until the provider confirms
the result. The daily count starts again at midnight in the workspace time zone.

Basewright uses the employee’s **Sends as** address and email display name, adds the configured
CC addresses, and places the custom signature above the final disclosure. The
disclosure says “Written by an AI assistant.” When a signed-in person approved the
send on screen, it says “Written by an AI assistant and checked by our team.”
Practice runs never send.

The optional incoming job runs once when sync files a new message addressed to the
employee in To or CC at any assigned mailbox. Copies in several mailboxes start one job. The employee needs read access to the mail record.
The job gets the readable mail fields as untrusted data in its brief. Automatic
replies, bulk and list mail, mail from any employee’s read or send address, and mail
received while the employee is paused are skipped. Only the selected receive job
starts from mail filed by sync. Other record changes and scheduled jobs keep their
usual triggers. An employee can send one automatic response to a correspondent
from a receive job. Later responses to that correspondent need review until a
person approves a response. An admin controls the selected job and its instructions.

### Email account API

Set `email` on `PUT /api/v1/agents/employees/{name}` as a signed-in admin. Omit
it to keep the existing setting, or set it to `null` to turn email off. The employee
detail returns `email: null` or the following fields.

| Field | Meaning |
| --- | --- |
| `connector` | The outgoing entity’s sending connector, such as `microsoft365.mail`. |
| `mailbox` | The first read mailbox. Read-only inside `email`. |
| `display_name` | The name recipients see on mail from the employee. |
| `approval` | `manager`, `known_threads`, or `auto`. |
| `daily_cap` | The daily send limit for automatic sending in `known_threads` and `auto`. Defaults to 20. |
| `sent_today` | Successful sends by this employee today. Read-only. |
| `always_cc` | A list of addresses added as CC on every send. Defaults to an empty list. |
| `on_receive_job` | An existing job ID for this employee, or `null`. Selecting a job requires a read mailbox. |
| `signature` | Optional plain text above the automatic disclosure. |

Employee detail and lists include the top-level `mailboxes` (an array), `mailbox` (first or null) and `send_from` fields.
The list also includes `email_on`.
On PUT, omit `send_from` to keep it or send `null` to clear it. Email requires
`send_from`, and the chosen connector must allow that address. `GET /api/v1/agents`
also gives signed-in admins `mailboxes` for reading and `send_addresses`, a map of
connector IDs to their allowed sending addresses.

## What it can never do

- Sign in, or be used with a password.
- Go beyond its roles or its tool list.
- Make an approval decision. A move marked `approval:` is refused for an employee even
  when its role is listed. Automatic email sends are handled by Basewright’s sending worker.
- Manage employees, providers or skills.

Every tool call it makes is in the task's log, and every change it makes is in the audit
log under its own account with the surface `agent`.

## Tasks, jobs and questions

Open an employee from the card grid to see **Chat**, **Work** and **Training**.
The cards show tasks started this week, monthly spend against budget, and the most
recent training score. On a phone, **Setup** opens the instructions, memory,
schedule, email, and role and access cards.

Ask for work in Chat. When the employee needs to use tools or records, choose
**Run as a task** to queue it, or **Just answer here** to continue in chat.
The task card shows the status and links to its details. You can save a finished
task as a training case to practice later. Tasks run one at a time per employee
on the server, in the order they were queued.

**Work** shows task history. Filter it by the work that needs attention, failed
runs, a specific job, or work from chat. Use **Retry** on a failed task or job
run to start a fresh run with the same request.

A job is one of:

- **When a record is added or changed**: the employee gets one task per record. The
  employee's own changes do not start its own job.
- **On a schedule**: every N minutes, five or more.

**Needs you** appears when there is something to review. It shows open questions
and outgoing email drafts the manager can act on, including drafts from jobs.
Open the draft to review it, or use **Send back** or **Approve and send** to make
the same decision available on the record page.

When the employee is unsure, it asks its manager and waits. Choose a suggested
answer to continue the run and save the answer to memory. Choose **Answer…**
to write an answer and decide whether to remember it.

A task that cannot reach its model fails with the reason. A server restart does not lose
work: queued tasks stay queued and a task that was mid-step is picked up again.

## Chat and onboarding

Chat opens by default on the employee page. Its manager or an admin can talk to
the employee. The employee uses its own account, with its assigned roles, tools
and limits.
**New chat** starts a separate conversation. Your past conversations are listed by
most recent activity. On a phone, open the list with **Chats**. The first exchange
supplies a short title. A greeting uses the topic of the reply, skipping greetings
and self-introductions and omitting known people’s names. If neither message supplies
a topic, the title is **New chat**. Existing automatic titles that begin with a greeting
or a known person’s name are refreshed on upgrade. Select a conversation to reopen it
or use the controls next to it to rename or remove it from your list. Your renamed titles
are preserved. Only the person who started a conversation can see it and answer its
questions. Removing a conversation keeps its run for audit and cost history.

**Role and access** shows the employee's current model. Replies show the provider-reported
model, with the requested or default model and then the provider title as fallbacks.
Replies also show a selected low, medium or high effort. While a reply is running,
the chat shows the newest step and a count. Expand the steps to read earlier
ones from that reply. The list starts collapsed under a finished reply and is
also available on the task page. Chat runs and their live steps are private to
the person who started the chat.

In chat the employee can use `remember` to save a preference, `save_skill` to
draft a procedure, and `list_jobs` and `remove_job` to list or remove its own jobs.
When you ask it to do recurring work, `propose_job` displays a card with the
trigger, task, and whether the job is on. An update shows the changed fields
with their previous and proposed values.

A signed-in admin can choose **Create** or **Update**, open the usual job dialog
with **Edit**, or choose **Dismiss**. The card is read-only for other people.
The job changes when an administrator applies the card. If the job changed since
the proposal, **Refresh** asks the employee to make a new proposal. Applied cards
show who decided and link to the job in the employee's **Schedule**.

Job and skill setup tools are available only in chat. The employee may change
only the skills on its own list and can have up to 20 jobs.

## Skills

Skills are not a separate store. They are the records of one entity of your app: the one
that declares `skills:` in the contract. The same records are what the app publishes to
outside AI agents as skills, so a skill is written once and used by both.

```yaml
AgentSkill:
  skills: { name: slug, description: summary, body: steps }
  fields:
    slug:    { type: text, required: true, unique: true }
    summary: { type: text, required: true }
    steps:   { type: text, required: true }
```

- People add and edit skills on that entity's own pages, under its access rules.
- Each employee has a list of the skills it uses. It sees their names and one-line
  descriptions at the start of a task and reads one in full with `load_skill`.
- A skill an employee writes in a chat is saved as one of these records by its own
  account, so its role must be allowed to create them, and the write is in the audit
  log. The new skill goes on that employee's list only. Add it to another employee's
  list to share it.
- An employee uses a skill only while its own account may read that record. Where the
  app publishes skills through a lifecycle (draft, published), a skill the employee
  drafts is not used until a person publishes it.
- Every gallery template except the empty one ships this entity as `AgentSkill`.
- An app with no such entity has no skills. The employee says so when asked to write
  one, and keeps the steps in the job's task or its memory instead.

The admin `GET /agents` lists every skill. Each includes `status` (its lifecycle
value, or `null`), `live` (whether `skills.when` holds for the admin, or `true`
without a condition), and `replaces` (the previous record's ID, or `null`) when
exactly one `ref` field points back to the skill entity. Without a unique self-reference,
the screen groups names by their `-v<N>` suffix, with the bare name as version 1.
`skill_states` lists lifecycle values and labels in order as `{value, label}` and
is empty without a lifecycle. Use `?lang=ms` or `?lang=zh-CN` for localized enum labels.
The Skills card finds the latest versions within the selected status. The employee
picker offers the latest live versions and keeps existing assignments visible.

## Learning

Nothing is retrained. The employee improves because it reads its memory at the start of
every task:

- answers its manager chose to keep,
- feedback given on a finished task,
- corrections and preferences its manager gives it in a chat,
- facts added by the manager with **Teach** in the **Memory** card,
- notes it saves itself with `remember`.

When a reply saves a fact, **Saved to memory** shows the subject with **Edit**
and **Undo**. You can also read or remove a fact in the **Memory** card. The
employee reads the newest 40 facts before each task.

## API

Employee routes under `/api/v1/agents` need a signed-in person or an admin key.
Employees themselves are refused. The shared live feed uses `/api/v1/live`.

| Route | Does |
| --- | --- |
| `GET /agents` | Employees you manage, open questions, and for admins providers, the `modes` this server can run, skills (with `status`, `live`, and `replaces` where applicable), `skill_states`, and Docker status in `commands.docker`. Employee cards include `tasks_this_week`, `month.done`, `month.failed`, `last_training` and `drafts_waiting`. Each provider includes `supports_effort`, `isolation`, and `native_login_approved`. |
| `GET /agents/docker` | Cached Docker status (admin). Returns `available`, `image`, and `building` booleans, with a plain-text `error` after a failed build. |
| `POST /agents/docker/image` | Start or join a background build of the CLI image (admin). Returns `202` with `building: true`. Poll Docker status to see the result. |
| `PUT /agents/providers/{name}`, `DELETE`, `POST …/check` | Manage a provider (admin). New CLI providers default to `container` when Docker is available. To create or switch to a sandbox, send `isolation: "sandbox"` and `native_login_approved: true` together. If approval is required, PUT returns `409` with the field error code `native_login_needs_approval`. For Claude Code, Check probes the CLI's default and returns it in `detail.default_model` when detected. |
| `POST /agents/providers/{name}/cli-signin`, `GET`, `DELETE`, `POST …/cli-signin/code` | Start, view or cancel a container CLI sign-in, or submit the Claude Code verification code (admin). |
| `GET /agents/chatgpt`, `PUT`, `DELETE`, `POST …/start`, `POST …/finish`, `GET …/models` | The caller's own ChatGPT sign-in, when `/meta` has `chatgpt: true`. `start` returns the `url` to open. `finish` takes the `address` the browser ended at. `PUT` takes `on`, `tasks` and `model`. Signed-in screen only. |
| `GET /agents/providers/{name}/models` | List model suggestions (admins and signed-in managers of at least one employee). Returns `{models: [{id, label}], source, default, supports_effort}` with `source: "provider"` for an API list or `"none"` otherwise. `default` is the saved provider model, the last detected Claude Code model if no model is saved, or `null` when neither applies. An upstream failure returns an empty list with an `error` hint and still includes `default`. Model listing uses stored detections. |
| `PUT /agents/employees/{name}`, `GET`, `DELETE` | Manage an employee (create and edit: admin on the screen). `name` is the account ID, `title` is the job title, and `display_name` is an optional personal name of 1–40 characters on one line after trimming. Empty or null clears it. Omission on update keeps the saved name. The nullable `effort` setting takes `off`, `low`, `medium`, or `high`. Empty or null uses the provider default. Employee detail includes `default_model`, `provider_title`, `supports_effort`, `tasks_this_week`, `month.done`, `month.failed`, `last_training`, `last_job_at`, and each job’s `last_ran_at`. For the manager on screen, `drafts` lists visible outgoing mail decisions with the originating run and job title when available. |
| `POST /agents/employees/{name}/runs` | Hand over a task `{ "task": "…" }`. Add `conversation` and `turn` to accept an offer from your own chat. Repeating the same choice returns the existing task. |
| `GET /agents/employees/{name}/chats` | List up to 100 of your conversations, most recent activity first |
| `GET /agents/employees/{name}/chat?conversation={id}` | Open one of your conversations. Omit `conversation` for the most recent visible one. Assistant messages have `model`, `provider_title`, `effort`, and `turn`. Replies may include `offer_task` and `saved_memory`. The response includes safe `progress` steps, `job_proposals` and tasks started from this conversation with their `chat_turn`. |
| `POST /agents/employees/{name}/chat` | Send `{ "message": "…", "conversation": "…" }` to continue a conversation, or send `"new": true` to start one. Omit both to use the most recent visible conversation, starting a new one if there is no conversation or the last one failed or was stopped. An optional `effort` overrides the employee setting. An explicit empty string or null uses the provider default. Signed-in screen only. |
| `PATCH /agents/employees/{name}/chats/{id}` | Rename one of your conversations with `{ "title": "…" }`. Use an empty title to restore the first message as its title. Returns the updated list. Signed-in screen only. |
| `DELETE /agents/employees/{name}/chats/{id}` | Remove one of your conversations from the list and return the updated list. Queued or running conversations return `409`. The run stays in audit and cost history. Signed-in screen only. |
| `POST /agents/employees/{name}/jobs`, `PUT …/jobs/{id}`, `DELETE` | Jobs (admin) |
| `POST /agents/job-proposals/{id}/apply` | Apply one of your chat's proposals with jobs API permissions. An optional body supplies edited job fields. Returns the applied card with `applied_job`, `decided_by`, and `decided_at`. A repeated decision returns `409 job_proposal_decided`. A changed or deleted job returns `409 stale_job_proposal`. |
| `POST /agents/job-proposals/{id}/dismiss` | Dismiss a proposal in your chat with jobs API permissions. Returns the dismissed card and its decision metadata. |
| `GET /live/stream`, `GET /live` | Shared live updates include `agent_runs` when the caller has recent visible progress. Each item includes `id`, `status`, `turn`, `revision`, and safe `progress` for the current turn. Poll the run or chat endpoint to recover its full progress. |
| `POST /agents/employees/{name}/memory`, `DELETE …/memory/{id}` | Memory rows include `from_chat` for facts saved in your own chat. |
| `GET /agents/runs`, `GET /agents/runs/{id}` | Runs with `model`, nullable `effort` and `from_chat` for work started from a chat offer. Run detail includes `job_title` for jobs that still exist, the log and its safe `progress` list. Chat runs are visible only to the person who started them. |
| `POST /agents/runs/{id}/retry` | Retry a failed task or job run as a new task with the same text and record link. Available to the employee's manager or a signed-in admin. Returns `201` with the new run's `id` and `status: "queued"`. Ineligible runs return `409`, and runs outside the caller's view return `404`. |
| `POST /agents/runs/{id}/stop`, `POST …/feedback` | Stop a task, give feedback |
| `GET /agents/questions`, `POST /agents/questions/{id}/answer` | Questions include `suggestions` when supplied by the employee. |

MCP `describe_app` includes `employee_names` when personal names are set. It maps
account IDs to `display_name` and `title`, so clients can refer to employees by name
while still using their account IDs for record fields.

The chat-only `propose_job` tool accepts `job` (the existing job ID for an update),
`title`, `kind` (`watch` or `schedule`), `entity`, `event` (`added` or
`changed`), `every_minutes`, `task`, and `enabled`. An update may supply
only the fields it wants to change. Watch jobs use the jobs API's stored
`created` value for `added`. The chat's proposal payload includes `changes`
as `{field, before, after}` entries and only includes `actions` when the
caller may make a decision.

MCP `describe_app` includes `employee_names` when personal names are set. It maps
account IDs to `display_name` and `title`, so clients can refer to employees by name
while still using their account IDs for record fields.

The chat-only `propose_job` tool accepts `job` (the existing job ID for an update),
`title`, `kind` (`watch` or `schedule`), `entity`, `event` (`added` or
`changed`), `every_minutes`, `task`, and `enabled`. An update may supply
only the fields it wants to change. Watch jobs use the jobs API's stored
`created` value for `added`. The chat's proposal payload includes `changes`
as `{field, before, after}` entries and only includes `actions` when the
caller may make a decision.

## Limits to know

- One task runs at a time per server.
- A command-line task that is already running is not killed by **Stop**. Its token is
  cancelled, so it can do nothing more, and it ends within ten minutes.
- Cost is an estimate from token counts and your prices unless the provider reports one.
- The employee's data goes to the provider you chose. Pick a provider your data may go to.
