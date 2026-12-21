"use client";
// The contact and registration forms post to this site's own route handlers,
// which create the record in Basewright with the site key. The engine's own
// refusal (event full, already registered, bad email) is shown as it comes.
import { useState } from "react";

function useSubmit(url: string) {
  const [state, setState] = useState<{ ok?: boolean; message?: string; busy?: boolean }>({});
  async function onSubmit(e: React.FormEvent<HTMLFormElement>) {
    e.preventDefault();
    setState({ busy: true });
    const data = Object.fromEntries(new FormData(e.currentTarget));
    const res = await fetch(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(data) });
    const json = await res.json().catch(() => ({}));
    setState({ ok: res.ok, message: json.message });
    if (res.ok) e.currentTarget.reset();
  }
  return { state, onSubmit };
}

function Result({ state, done }: { state: { ok?: boolean; message?: string }; done: string }) {
  if (state.ok === undefined) return null;
  return <p className={state.ok ? "notice ok" : "notice err"}>{state.ok ? done : state.message ?? "Something went wrong. Please try again."}</p>;
}

export function ContactForm({ page }: { page: string }) {
  const { state, onSubmit } = useSubmit("/api/enquiry");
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
      <button className="button" disabled={state.busy}>Send</button>
      <Result state={state} done="Thank you. We will reply within one working day." />
    </form>
  );
}

export function RegisterForm({ event }: { event: string }) {
  const { state, onSubmit } = useSubmit("/api/register");
  return (
    <form className="form" onSubmit={onSubmit}>
      <input type="hidden" name="event" value={event} />
      <label>Name<input name="name" required maxLength={120} /></label>
      <label>Email<input name="email" type="email" required /></label>
      <label>Company<input name="company" maxLength={120} /></label>
      <label>Phone<input name="phone" /></label>
      <input className="hp" name="website" tabIndex={-1} autoComplete="off" aria-hidden="true" />
      <button className="button" disabled={state.busy}>Register</button>
      <Result state={state} done="You are registered. We will email the joining details." />
    </form>
  );
}
