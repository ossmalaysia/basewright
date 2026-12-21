import { submit } from "@/lib/forms";

export function POST(req: Request) {
  return submit(req, "Enquiry", ["name", "email", "company", "phone", "topic", "message", "page"]);
}
