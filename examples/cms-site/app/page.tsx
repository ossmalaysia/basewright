import type { Metadata } from "next";
import { notFound } from "next/navigation";
import Sections from "@/components/Sections";
import { homePage, sections, media } from "@/lib/content";

export const revalidate = 300;

export async function generateMetadata(): Promise<Metadata> {
  const p = await homePage();
  return p ? { title: { absolute: p.meta_title ?? p.title }, description: p.meta_description, alternates: { canonical: "/" }, openGraph: { images: p.og_image ? [media(p.og_image)!] : undefined } } : {};
}

export default async function Home() {
  const p = await homePage();
  if (!p) notFound();
  return <Sections list={await sections(p.id)} />;
}
