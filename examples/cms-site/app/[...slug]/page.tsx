import type { Metadata } from "next";
import { notFound } from "next/navigation";
import Sections from "@/components/Sections";
import { ContactForm } from "@/components/Forms";
import { pageBySlug, pages, sections, media } from "@/lib/content";

export const revalidate = 300;

type Props = { params: Promise<{ slug: string[] }> };

export async function generateStaticParams() {
  return (await pages()).filter((p) => p.kind !== "Home").map((p) => ({ slug: p.slug.split("/") }));
}

export async function generateMetadata({ params }: Props): Promise<Metadata> {
  const slug = (await params).slug.join("/");
  const p = await pageBySlug(slug);
  if (!p) return {};
  return { title: p.meta_title ? { absolute: p.meta_title } : p.title, description: p.meta_description, alternates: { canonical: `/${slug}` }, openGraph: { images: p.og_image ? [media(p.og_image)!] : undefined } };
}

export default async function CmsPage({ params }: Props) {
  const slug = (await params).slug.join("/");
  const p = await pageBySlug(slug);
  if (!p || p.kind === "Home") notFound();
  return (
    <>
      <Sections list={await sections(p.id)} />
      {p.slug === "contact" && (
        <section className="wrap block narrow">
          <ContactForm page={`/${p.slug}`} />
        </section>
      )}
    </>
  );
}
