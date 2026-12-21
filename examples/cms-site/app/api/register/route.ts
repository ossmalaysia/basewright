import { submit } from "@/lib/forms";

export function POST(req: Request) {
  return submit(req, "Registration", ["event", "name", "email", "company", "phone", "note"]);
}
