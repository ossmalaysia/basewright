import Link from "next/link";
import type { Metadata } from "next";
import { events, when } from "@/lib/content";

export const revalidate = 300;
export const metadata: Metadata = { title: "Workshops and events", alternates: { canonical: "/events" } };

export default async function Events() {
  const list = await events();
  return (
    <section className="wrap block">
      <h1>Workshops and events</h1>
      <table className="table">
        <thead><tr><th>Event</th><th>Region</th><th>When</th><th>Registration</th></tr></thead>
        <tbody>
          {list.map((e) => (
            <tr key={e.id}>
              <td><Link href={`/events/${e.slug}`}>{e.title}</Link><br /><span className="muted small">{e.kind}</span></td>
              <td>{e.region}</td>
              <td>{when(e.starts_at)}</td>
              <td><span className={`pill ${e.status.toLowerCase()}`}>{e.status === "Open" ? "Open" : "Closed"}</span></td>
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  );
}
