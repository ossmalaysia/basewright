import type { Metadata } from "next";
import { notFound } from "next/navigation";
import { RegisterForm } from "@/components/Forms";
import { eventBySlug, events, md, media, responsive, when } from "@/lib/content";
import { jsonLd } from "@/lib/safe";

export const revalidate = 300;
type Props = { params: Promise<{ slug: string }> };

export async function generateStaticParams() {
  return (await events()).map((e) => ({ slug: e.slug }));
}

export async function generateMetadata({ params }: Props): Promise<Metadata> {
  const e = await eventBySlug((await params).slug);
  return e ? { title: e.title, description: e.summary, alternates: { canonical: `/events/${e.slug}` }, openGraph: { images: e.image ? [media(e.image)!] : undefined } } : {};
}

export default async function EventPage({ params }: Props) {
  const e = await eventBySlug((await params).slug);
  if (!e) notFound();
  const ld = { "@context": "https://schema.org", "@type": "Event", name: e.title, startDate: e.starts_at, endDate: e.ends_at, description: e.summary,
    eventAttendanceMode: e.region === "Online" ? "https://schema.org/OnlineEventAttendanceMode" : "https://schema.org/OfflineEventAttendanceMode",
    location: e.region === "Online" ? { "@type": "VirtualLocation", url: "/events/" + e.slug } : { "@type": "Place", name: e.venue, address: e.region } };
  return (
    <article className="wrap block narrow">
      <script type="application/ld+json" dangerouslySetInnerHTML={{ __html: jsonLd(ld) }} />
      <p className="tag">{e.kind} · {e.region}</p>
      <h1>{e.title}</h1>
      <p className="lead">{e.summary}</p>
      <dl className="facts">
        <dt>When</dt><dd>{when(e.starts_at, e.ends_at)}</dd>
        <dt>Where</dt><dd>{e.venue}</dd>
        <dt>Fee</dt><dd>{e.fee ? `RM ${e.fee.toLocaleString("en-MY")}` : "Free"}</dd>
      </dl>
      {e.image && <img className="wide" {...responsive(e.image)!} alt={e.image_alt ?? ""} />}
      <div className="prose" dangerouslySetInnerHTML={{ __html: md(e.body) }} />
      <h2>Register</h2>
      {e.status === "Open" ? <RegisterForm event={e.id} /> : <p className="notice">Registration for this event is closed.</p>}
    </article>
  );
}
