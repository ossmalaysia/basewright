// Redirects for old addresses come from the Redirect records in Basewright,
// read once at build time (rebuild after adding one).
const URL = process.env.BASEWRIGHT_URL ?? "http://127.0.0.1:8080";
const KEY = process.env.BASEWRIGHT_API_KEY;

/** @type {import('next').NextConfig} */
const config = {
  async redirects() {
    try {
      const res = await fetch(`${URL}/api/v1/records/Redirect?limit=1000`, { headers: KEY ? { Authorization: `Bearer ${KEY}` } : {} });
      if (!res.ok) return [];
      const { items } = await res.json();
      return items.map((r) => ({ source: r.from_path.replace(/\/$/, "") || "/", destination: r.to_path, permanent: r.permanent !== false }));
    } catch {
      return [];
    }
  },
};
export default config;
