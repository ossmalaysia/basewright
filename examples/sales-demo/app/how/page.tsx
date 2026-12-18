import { session } from "@/lib/session";

export const dynamic = "force-dynamic";

const PROMPT = `Build a Next.js sales app on the Basewright backend at BASEWRIGHT_URL.
Read the live contract from /api/v1/meta. Show a pipeline board with one
column per lifecycle state, buttons only for the moves the contract allows,
a form to add a deal, and pages for companies and contacts. Put no business
rules in the front-end: when Basewright refuses something, show its message.`;

export default async function How() {
  const basewright = await session();
  const meta = await basewright.meta();
  const life = meta.entities.Deal.lifecycle;
  const rules = (meta.entities.Deal.invariants ?? []).map((i: any) => `${i.expr}   (${i.message})`);
  return (
    <div className="prose">
      <h1>How this demo was built</h1>
      <p className="sub">Two parts, each with its own job.</p>
      <h2>1. The backend: Basewright</h2>
      <p>
        One open-source program, deployed here as a Cloudflare Worker. The app&apos;s data, rules and workflow live in one
        contract. AI can propose changes to it, a person approves them, and Basewright enforces them on every screen, API call and
        AI client.
      </p>
      <h2>2. The front-end: written by Claude Code</h2>
      <p>Claude Code wrote this Next.js app from a short brief like the one below, reading the backend&apos;s live contract:</p>
      <pre>{PROMPT}</pre>
      <p>Because the rules live in Basewright, the front-end never re-implements them. These are read from the backend right now:</p>
      <pre>{`Stages:        ${life.states.join(" → ")}
Allowed moves: ${life.transitions.map((t: any) => `${t.from.join("/")} → ${t.to}`).join(", ")}
Rules:         ${rules.join("\n               ")}
Lost needs:    ${life.transitions.find((t: any) => t.guard)?.message ?? "-"}`}</pre>
      <h2>Try it</h2>
      <ul>
        <li>On the pipeline, mark a deal lost without a reason: Basewright refuses, and its message shows on the card.</li>
        <li>Add a deal with a negative amount: refused by the contract&apos;s rule, not by this page.</li>
        <li>Only the moves the contract allows have buttons: a Lead can be qualified or lost, never won directly.</li>
      </ul>
      <p>
        Run your own: <a href="https://basewright.ossmalaysia.com">basewright.ossmalaysia.com</a>, or the source of this demo on{" "}
        <a href="https://github.com/ossmalaysia/basewright/tree/main/examples/sales-demo">GitHub</a>.
      </p>
    </div>
  );
}
