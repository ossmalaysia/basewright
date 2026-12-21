// One component per Section kind. Adding a kind in the contract means adding a case here.
import Link from "next/link";
import { md, media, responsive, when, articles, clients, events, testimonials, type Section } from "@/lib/content";

function Button({ s }: { s: Section }) {
  return s.button_label && s.button_url ? (
    <Link className="button" href={s.button_url}>
      {s.button_label}
    </Link>
  ) : null;
}

function Html({ text, className }: { text?: string; className?: string }) {
  return <div className={className ?? "prose"} dangerouslySetInnerHTML={{ __html: md(text) }} />;
}

async function SectionView({ s }: { s: Section }) {
  switch (s.kind) {
    case "Hero":
      return (
        <section className="hero" style={s.image ? { backgroundImage: `linear-gradient(90deg, rgba(8,24,44,.88), rgba(8,24,44,.35)), url(${media(s.image)})` } : undefined}>
          <div className="wrap">
            <h1>{s.heading}</h1>
            <Html text={s.body} className="lead" />
            <Button s={s} />
          </div>
        </section>
      );
    case "Cards": {
      // each `### Heading` in the text starts a card
      const cards = (s.body ?? "").split(/^### /m).filter((c) => c.trim());
      return (
        <section className="wrap block">
          {s.heading && <h2>{s.heading}</h2>}
          <div className="cards">
            {cards.map((c, i) => {
              const [title, ...rest] = c.split("\n");
              return (
                <div className="card" key={i}>
                  <h3>{title}</h3>
                  <Html text={rest.join("\n")} />
                </div>
              );
            })}
          </div>
        </section>
      );
    }
    case "Call to action":
      return (
        <section className="cta">
          <div className="wrap">
            <h2>{s.heading}</h2>
            <Html text={s.body} className="lead" />
            <Button s={s} />
          </div>
        </section>
      );
    case "Clients": {
      const list = await clients();
      return (
        <section className="wrap block">
          {s.heading && <h2 className="center muted">{s.heading}</h2>}
          <div className="logos">
            {list.map((c) => (c.logo ? <img key={c.id} src={media(c.logo)!} alt={c.name} height={60} /> : <span key={c.id}>{c.name}</span>))}
          </div>
        </section>
      );
    }
    case "Testimonials": {
      const list = await testimonials();
      return (
        <section className="band">
          <div className="wrap block">
            {s.heading && <h2>{s.heading}</h2>}
            <div className="cards">
              {list.map((t) => (
                <figure className="card quote" key={t.id}>
                  <blockquote>“{t.quote}”</blockquote>
                  <figcaption>
                    <b>{t.person}</b>
                    <br />
                    {[t.role, t.company].filter(Boolean).join(", ")}
                  </figcaption>
                </figure>
              ))}
            </div>
          </div>
        </section>
      );
    }
    case "Events": {
      const list = (await events()).filter((e) => e.status === "Open").slice(0, 3);
      return (
        <section className="wrap block">
          {s.heading && <h2>{s.heading}</h2>}
          <div className="cards">
            {list.map((e) => (
              <Link className="card link" href={`/events/${e.slug}`} key={e.id}>
                <span className="tag">{e.kind} · {e.region}</span>
                <h3>{e.title}</h3>
                <p className="muted">{when(e.starts_at)}</p>
              </Link>
            ))}
          </div>
          <p><Link href="/events">All workshops →</Link></p>
        </section>
      );
    }
    case "Articles": {
      const list = await articles(3);
      return (
        <section className="wrap block">
          {s.heading && <h2>{s.heading}</h2>}
          <div className="cards">
            {list.map((a) => (
              <Link className="card link post" href={`/blog/${a.slug}`} key={a.id}>
                {a.cover && <img {...responsive(a.cover, "(max-width: 800px) 100vw, 360px")!} alt={a.cover_alt ?? ""} loading="lazy" />}
                <h3>{a.title}</h3>
                <p className="muted">{a.excerpt}</p>
              </Link>
            ))}
          </div>
        </section>
      );
    }
    case "FAQ":
      return (
        <section className="wrap block narrow">
          {s.heading && <h2>{s.heading}</h2>}
          <Html text={s.body} className="prose faq" />
        </section>
      );
    default: // Text
      return (
        <section className="wrap block narrow">
          {s.heading && <h2>{s.heading}</h2>}
          {s.image && <img className="wide" {...responsive(s.image)!} alt={s.image_alt ?? ""} loading="lazy" />}
          <Html text={s.body} />
          <Button s={s} />
        </section>
      );
  }
}

export default function Sections({ list }: { list: Section[] }) {
  return (
    <>
      {list.map((s) => (
        <SectionView s={s} key={s.id} />
      ))}
    </>
  );
}
