import "server-only";
import { BasewrightError, create } from "./basewright";

/** Create a record from a public form: only the listed fields pass, a filled honeypot is dropped silently. */
export async function submit(req: Request, entity: string, fields: string[]) {
  const body = await req.json().catch(() => null);
  if (!body || typeof body !== "object") return Response.json({ message: "Send the form again." }, { status: 400 });
  if (body.website) return Response.json({ ok: true }); // a bot filled the hidden field
  const data = Object.fromEntries(fields.filter((f) => typeof body[f] === "string" && body[f].trim() !== "").map((f) => [f, String(body[f]).trim()]));
  try {
    await create(entity, data);
    return Response.json({ ok: true });
  } catch (e) {
    if (e instanceof BasewrightError && e.status < 500) {
      // the engine's own words: "This event is full", "must be unique", an invalid email
      const msg = e.code === "not_unique" ? "You are already registered with this email." : e.status === 403 ? "Registration for this event is closed." : e.message;
      return Response.json({ message: msg }, { status: 422 });
    }
    return Response.json({ message: "We could not send this just now. Please email us instead." }, { status: 502 });
  }
}
