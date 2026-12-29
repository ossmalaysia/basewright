// "Preview on site" in Basewright opens /api/preview?token=...&path=/blog/my-draft.
// The token is checked with Basewright, then this visitor's draft mode is turned
// on and the token kept in an HTTP-only cookie: their reads send it, so the draft
// shows with the site's real design. The link works for an hour.
import { cookies, draftMode } from "next/headers";
import { redirect } from "next/navigation";
import { checkPreview, PREVIEW_COOKIE } from "@/lib/basewright";
import { sitePath } from "@/lib/safe";

export async function GET(req: Request) {
  const url = new URL(req.url);
  const token = url.searchParams.get("token") ?? "";
  const path = sitePath(url.searchParams.get("path") ?? "/");
  // only a path on this site, never another address
  if (!token || !path) return new Response("Not a preview link", { status: 400 });
  if (!(await checkPreview(token))) return new Response("This preview link has expired. Open Preview on site again in Basewright.", { status: 401 });
  (await draftMode()).enable();
  (await cookies()).set(PREVIEW_COOKIE, token, { httpOnly: true, secure: url.protocol === "https:", sameSite: "lax", path: "/", maxAge: 3600 });
  redirect(path);
}
