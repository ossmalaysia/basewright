"use client";
// The contact and registration forms post straight from the visitor's browser
// to Basewright's public forms (`forms:` in the contract: POST /forms/contact,
// /forms/register), with no key. Basewright takes only the listed fields, limits
// entries per address, drops a filled honeypot, and refuses from other sites.
// Its own refusal (event full, already registered, bad email) is shown as it comes.
import { useState } from "react";

const BASEWRIGHT = process.env.NEXT_PUBLIC_BASEWRIGHT_URL ?? "http://127.0.0.1:8080";

function message(status: number, json: { error?: { code?: string; message?: string } }) {
  const e = json.error ?? {};
  if (e.code === "not_unique") return "You are already registered with this email.";
  if (e.code === "form_closed") return "Registration for this event is closed.";
  if (status === 429) return "Too many messages from your connection. Please try again in an hour, or email us.";
  if (status >= 500 || status === 0) return "We could not send this just now. Please email us instead.";
  return e.message;
}

function useSubmit(name: string) {
  const url = `${BASEWRIGHT}/forms/${name}`;
  const [state, setState] = useState<{ ok?: boolean; message?: string; busy?: boolean }>({});
  async function onSubmit(e: React.FormEvent<HTMLFormElement>) {
    e.preventDefault();
    setState({ busy: true });
    const form = e.currentTarget;
    const data = Object.fromEntries(new FormData(form));
    const res = await fetch(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(data) }).catch(() => null);
    const json = res ? await res.json().catch(() => ({})) : {};
    setState({ ok: !!res?.ok, message: res?.ok ? undefined : message(res?.status ?? 0, json) });
    if (res?.ok) form.reset();
  }
  return { state, onSubmit };
}

function Result({ state, done }: { state: { ok?: boolean; message?: string }; done: string }) {
  if (state.ok === undefined) return null;
  return <p className={state.ok ? "notice ok" : "notice err"}>{state.ok ? done : state.message ?? "Something went wrong. Please try again."}</p>;
}

export function ContactForm({ page }: { page: string }) {
  const { state, onSubmit } = useSubmit("contact");
  return (
    <form className="form" onSubmit={onSubmit}>
      <input type="hidden" name="page" value={page} />
      <label>Name<input name="name" required maxLength={120} /></label>
      <label>Email<input name="email" type="email" required /></label>
      <label>Company<input name="company" maxLength={120} /></label>
      <label>Topic
        <select name="topic" defaultValue="Services">
          <option>Services</option><option>Training</option><option>Partnership</option><option>Other</option>
        </select>
      </label>
      <label className="full">Message<textarea name="message" required rows={5} maxLength={4000} /></label>
      <input className="hp" name="website" tabIndex={-1} autoComplete="off" aria-hidden="true" />
      <button type="submit" className="button" disabled={state.busy}>Send</button>
      <Result state={state} done="Thank you. We will reply within one working day." />
    </form>
  );
}

export function RegisterForm({ event }: { event: string }) {
  const { state, onSubmit } = useSubmit("register");
  return (
    <form className="form" onSubmit={onSubmit}>
      <input type="hidden" name="event" value={event} />
      <label>Name<input name="name" required maxLength={120} /></label>
      <label>Email<input name="email" type="email" required /></label>
      <label>Company<input name="company" maxLength={120} /></label>
      <label>Phone<input name="phone" /></label>
      <input className="hp" name="website" tabIndex={-1} autoComplete="off" aria-hidden="true" />
      <button type="submit" className="button" disabled={state.busy}>Register</button>
      <Result state={state} done="You are registered. We will email the joining details." />
    </form>
  );
}
