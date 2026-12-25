// A local IndieAuth issuer for the sign-in test (signin.spec.ts): one person
// whose profile page names its endpoints, an authorization page with an
// "Approve" button, and a token endpoint that checks the code's PKCE
// verifier, client and redirect before returning `me`. Plain HTTP on
// loopback, which Vulcan accepts for IndieAuth because it never leaves the
// machine; no real accounts and no network.
import { createHash, randomBytes } from "node:crypto";
import { createServer } from "node:http";

/** Starts the issuer on `port`; its person is `${origin}/eric`. */
export function startIssuer(port) {
  const origin = `http://127.0.0.1:${port}`;
  const me = `${origin}/eric`;
  // code -> the authorization request it answers; each code is used once.
  const codes = new Map();

  const server = createServer(async (request, response) => {
    const url = new URL(request.url ?? "/", origin);
    const send = (status, type, body, headers = {}) => {
      response.writeHead(status, { "Content-Type": type, "Cache-Control": "no-store", ...headers });
      response.end(body);
    };
    if (request.method === "GET" && url.pathname === "/eric") {
      send(
        200,
        "text/html; charset=utf-8",
        `<!doctype html><link rel="authorization_endpoint" href="/auth">` +
          `<link rel="token_endpoint" href="/token"><title>Eric</title><h1>Eric</h1>`,
      );
    } else if (request.method === "GET" && url.pathname === "/auth") {
      const params = url.searchParams;
      if (params.get("response_type") !== "code" || params.get("code_challenge_method") !== "S256") {
        send(400, "text/plain", "unsupported authorization request");
        return;
      }
      const code = randomBytes(16).toString("hex");
      codes.set(code, {
        clientId: params.get("client_id"),
        redirectUri: params.get("redirect_uri"),
        challenge: params.get("code_challenge"),
      });
      const back = new URL(params.get("redirect_uri") ?? "");
      back.searchParams.set("code", code);
      back.searchParams.set("state", params.get("state") ?? "");
      const escape = (text) => text.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
      send(
        200,
        "text/html; charset=utf-8",
        `<!doctype html><title>Test issuer</title><h1>Sign in to ${escape(params.get("client_id") ?? "")}</h1>` +
          `<p>Signing in as ${escape(me)}.</p><a href="${escape(back.href)}">Approve</a>`,
      );
    } else if (request.method === "POST" && url.pathname === "/token") {
      let body = "";
      for await (const chunk of request) body += chunk;
      const form = new URLSearchParams(body);
      const grant = codes.get(form.get("code") ?? "");
      codes.delete(form.get("code") ?? "");
      const verifier = form.get("code_verifier") ?? "";
      const challenge = createHash("sha256").update(verifier).digest("base64url");
      if (
        !grant ||
        form.get("grant_type") !== "authorization_code" ||
        form.get("client_id") !== grant.clientId ||
        form.get("redirect_uri") !== grant.redirectUri ||
        challenge !== grant.challenge
      ) {
        send(400, "application/json", JSON.stringify({ error: "invalid_grant" }));
        return;
      }
      send(200, "application/json", JSON.stringify({ me }));
    } else {
      send(404, "text/plain", "not found");
    }
  });
  server.listen(port, "127.0.0.1");
  return { server, me };
}
