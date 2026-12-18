# Next.js on a Basewright backend

A small pipeline board. Stages, allowed moves and the weighted totals all come
from Basewright; the page holds no business rules. Try moving a deal to **Lost**:
the engine refuses it (the contract requires a lost reason) and the page shows
the engine's own message.

```bash
basewright dev --template crm
```

```bash
npm install
```

```bash
npm run dev
```

Open `http://localhost:3000`. Add a company and some deals first at
`http://localhost:8080`.

- `lib/basewright.ts` — server-side client. Reads `BASEWRIGHT_URL` and `BASEWRIGHT_API_KEY`.
- `app/page.tsx` — server component reading the contract (`/meta`) and records.
- `app/actions.ts` — server action that asks Basewright to move a deal.

Against a real server, copy `.env.example` to `.env.local` and set an API key
created in Basewright Settings → API keys.
