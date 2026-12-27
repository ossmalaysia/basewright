# Start an app with Claude or ChatGPT

An empty app opens on **Let's build your app**. The page leads its admin through four steps and goes on by itself:

1. **Connect** Claude or ChatGPT to the app, and choose **Build the app with me** on the permission page.
2. **Send the message.** The page writes it and opens a new chat with it.
3. **Answer the questions.** The assistant asks about ten, one at a time, and sums up what it understood.
4. **Check the first version and turn it on.** The page tells what the app keeps track of, who can do what, and the rules it always keeps. **Ask … to change it** goes back to the chat; the next version opens by itself.

Nothing is live before step 4, and only an admin can turn it on. A ready-made app or an empty one can still be chosen below the first step.

## What it needs

| Assistant | Needs |
|---|---|
| Claude (web, desktop, phone) | A public https address. Any plan can add a custom connector. On Team and Enterprise an owner adds it once for everyone |
| ChatGPT | A public https address, and Business, Enterprise or Edu. An admin of that plan adds it once |
| Claude Code | Nothing: it also reaches an address on the same computer or network |

Connecting takes a computer once. The other steps also work on a phone. The plans are Anthropic's and OpenAI's and can change; the names on the page are in `ASSISTANTS` in `ui/index.html`.

The page compares the app's address with the ones the internet can't reach (`http`, `localhost`, private networks, names without a dot) and then shows only the command for Claude Code. Set the address with `--public-url` or `BASEWRIGHT_PUBLIC_URL`.

## What the assistant gets

While the app is empty, an assistant that may build has one tool more, `first_app_guide`. It holds the questions to ask, what to agree on before sending, and a complete example contract that is accepted as it is. The tool is gone once the app has something in it; from then on [the Basewright skill](../skills/basewright/SKILL.md) and `get_contract` do the work.

The assistant sends the version with `propose_change`, like any change. A version with a mistake is refused with the reason, so the assistant can put it right before the owner sees it.

## Rules

- A version can be proposed before the app exists. Nothing is created until it is approved or a ready-made app is chosen.
- An assistant can never approve. It works under the name of the person who connected it.
- When the first version is approved, or a ready-made app is chosen, other first versions still waiting are closed with a note. They stay in the list of changes.
- The page never swaps the version being read. A newer one waits behind a button.
- A first version never replaces an app. Approving it is refused if the app was started in the meantime.

## For hosts

`BASEWRIGHT_APP_TITLE` names the app until its first version gives it a title: in the menu, on the page, on the permission page, in the message and as the name of the connector.

`GET /api/v1/first-app` (admins) says how far the start is:

```json
{
  "empty": true,
  "title": "Orchard Dental",
  "address": "https://orchard.example.com/mcp",
  "public": true,
  "connections": [{ "name": "Claude", "can_build": true, "started": true }],
  "version": null
}
```

`connections` are the assistants connected by the person asking; `started` turns true when one has read the guide. `version` is the newest first version that waits: `created_by` sent it, `mine` says whether that was the person asking, `removes` lists what the app has now and this version takes away, and `contents` holds it in plain facts: records, who may do what, rules, and under `other` every part that isn't spelled out. An app with something in it answers `{ "empty": false }`.
