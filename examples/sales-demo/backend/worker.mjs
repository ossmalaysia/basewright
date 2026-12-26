import Engine from "./basewright-worker/build/index.js";
import { blocksPassword } from "./password.mjs";

export { Workspace } from "./basewright-worker/build/index.js";

export default class Demo extends Engine {
  fetch(request) {
    if (blocksPassword(new URL(request.url).pathname)) {
      return Response.json({
        error: { code: "demo_password", message: "The demo's passwords can't be changed.", field: null },
      }, { status: 403, headers: { "Cache-Control": "no-store" } });
    }
    return super.fetch(request);
  }
}
