// Leaves draft preview: the visitor sees published content again.
import { cookies, draftMode } from "next/headers";
import { redirect } from "next/navigation";
import { PREVIEW_COOKIE } from "@/lib/basewright";
import { sitePath } from "@/lib/safe";

export async function GET(req: Request) {
  (await draftMode()).disable();
  (await cookies()).delete(PREVIEW_COOKIE);
  redirect(sitePath(new URL(req.url).searchParams.get("path") ?? "/") ?? "/");
}
