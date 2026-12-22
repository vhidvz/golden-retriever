#!/usr/bin/env node
// A Streamable HTTP MCP server with the OAuth 2.1 profile for the client tests.
// Usage: node mcp-http-server.mjs [--auth] [--required-scope <scope>]
// It prints "listening <port>" on stdout once bound to 127.0.0.1 on an ephemeral port.

import http from "node:http";
import { createHash, randomBytes } from "node:crypto";

const authMode = process.argv.includes("--auth");
const scopeIndex = process.argv.indexOf("--required-scope");
const requiredScope = scopeIndex > -1 ? process.argv[scopeIndex + 1] : null;
// Advertise only the basic scope so a server requiring more exercises the step-up flow.
const minimalScopes = process.argv.includes("--minimal-scopes");

const clients = new Map();
const codes = new Map();
const accessTokens = new Map();
const refreshTokens = new Map();
let counter = 0;

const tools = [
  {
    name: "echo",
    description: "Echo the text",
    inputSchema: {
      type: "object",
      properties: { text: { type: "string" } },
      required: ["text"],
    },
    annotations: { readOnlyHint: true },
  },
];

function id(prefix) {
  counter += 1;
  return `${prefix}-${counter}`;
}

function readBody(request) {
  return new Promise((resolve) => {
    const chunks = [];
    request.on("data", (chunk) => chunks.push(chunk));
    request.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
  });
}

function json(response, status, value, headers = {}) {
  const body = JSON.stringify(value);
  response.writeHead(status, {
    "Content-Type": "application/json",
    "Content-Length": Buffer.byteLength(body),
    ...headers,
  });
  response.end(body);
}

async function mcp(request, response, base) {
  // Drain the request body before any early answer: answering a POST without reading its
  // body makes Node reset the keep-alive connection while the client is still sending.
  const text = await readBody(request);
  if (authMode) {
    const header = request.headers.authorization ?? "";
    const match = /^Bearer (.+)$/i.exec(header);
    const token = match ? accessTokens.get(match[1]) : undefined;
    if (!token) {
      return json(
        response,
        401,
        { error: "unauthorized" },
        {
          "WWW-Authenticate": `Bearer resource_metadata="${base}/.well-known/oauth-protected-resource/mcp", scope="mcp:tools"`,
        },
      );
    }
    if (requiredScope && !token.scope.split(/\s+/).includes(requiredScope)) {
      return json(
        response,
        403,
        { error: "insufficient_scope" },
        {
          "WWW-Authenticate": `Bearer error="insufficient_scope", scope="${requiredScope}", resource_metadata="${base}/.well-known/oauth-protected-resource/mcp"`,
        },
      );
    }
  }
  let message;
  try {
    message = JSON.parse(text);
  } catch {
    return json(response, 400, { error: "invalid_json" });
  }
  if (message.id === undefined) {
    response.writeHead(202);
    return response.end();
  }
  const { id: requestId, method, params } = message;
  const result = (value) => json(response, 200, { jsonrpc: "2.0", id: requestId, result: value });
  const error = (code, message) => json(response, 200, { jsonrpc: "2.0", id: requestId, error: { code, message } });

  switch (method) {
    case "server/discover":
      return result({
        resultType: "complete",
        supportedVersions: ["2026-07-28"],
        capabilities: { tools: {} },
        ttlMs: 0,
        cacheScope: "private",
      });
    case "initialize":
      return error(-32601, "This server has no initialize");
    case "tools/list":
      return result({ tools });
    case "tools/call": {
      const argument = params && params.arguments ? params.arguments.text : "";
      return result({ content: [{ type: "text", text: `echo: ${argument}` }], isError: false });
    }
    default:
      return error(-32601, "Method not found");
  }
}

function authorize(response, url, base) {
  const clientId = url.searchParams.get("client_id");
  const redirectUri = url.searchParams.get("redirect_uri");
  const state = url.searchParams.get("state");
  const challenge = url.searchParams.get("code_challenge");
  const method = url.searchParams.get("code_challenge_method");
  const scope = url.searchParams.get("scope") || "mcp:tools";
  const client = clients.get(clientId);
  if (!client || !redirectUri || !client.redirect_uris.includes(redirectUri) || !state || !challenge || method !== "S256") {
    response.writeHead(400, { "Content-Type": "text/plain" });
    return response.end("invalid authorization request");
  }
  const code = id("code");
  codes.set(code, { clientId, redirectUri, challenge, scope, used: false });
  const target = new URL(redirectUri);
  target.searchParams.set("code", code);
  target.searchParams.set("state", state);
  target.searchParams.set("iss", base);
  response.writeHead(302, { Location: target.toString() });
  return response.end();
}

async function token(request, response) {
  const fields = new URLSearchParams(await readBody(request));
  const grant = fields.get("grant_type");
  const clientId = fields.get("client_id");
  const client = clients.get(clientId);
  if (!client) return json(response, 400, { error: "invalid_client" });

  if (grant === "authorization_code") {
    const code = fields.get("code");
    const entry = codes.get(code);
    if (!entry || entry.used || entry.clientId !== clientId || entry.redirectUri !== fields.get("redirect_uri")) {
      return json(response, 400, { error: "invalid_grant" });
    }
    const verifier = fields.get("code_verifier") ?? "";
    const digest = createHash("sha256").update(verifier).digest("base64url");
    if (digest !== entry.challenge) return json(response, 400, { error: "invalid_grant" });
    entry.used = true;
    return issue(response, entry.clientId, entry.scope);
  }
  if (grant === "refresh_token") {
    const tokenValue = fields.get("refresh_token");
    const entry = refreshTokens.get(tokenValue);
    if (!entry || entry.clientId !== clientId) return json(response, 400, { error: "invalid_grant" });
    refreshTokens.delete(tokenValue);
    return issue(response, entry.clientId, entry.scope);
  }
  return json(response, 400, { error: "unsupported_grant_type" });
}

function issue(response, clientId, scope) {
  const access = id("access");
  const refresh = id("refresh");
  accessTokens.set(access, { clientId, scope });
  refreshTokens.set(refresh, { clientId, scope });
  return json(response, 200, {
    access_token: access,
    token_type: "Bearer",
    expires_in: 3600,
    refresh_token: refresh,
    scope,
  });
}

const server = http.createServer(async (request, response) => {
  const base = `http://127.0.0.1:${server.address().port}`;
  const url = new URL(request.url, base);
  const path = url.pathname;

  if (request.method === "GET" && (path === "/.well-known/oauth-protected-resource/mcp" || path === "/.well-known/oauth-protected-resource" || path === "/mcp/.well-known/oauth-protected-resource")) {
    return json(response, 200, {
      resource: `${base}/mcp`,
      authorization_servers: [base],
      scopes_supported: minimalScopes ? ["mcp:tools"] : ["mcp:tools", "mcp:write"],
    });
  }
  if (request.method === "GET" && (path === "/.well-known/oauth-authorization-server" || path === "/.well-known/openid-configuration")) {
    return json(response, 200, {
      issuer: base,
      authorization_endpoint: `${base}/authorize`,
      token_endpoint: `${base}/token`,
      registration_endpoint: `${base}/register`,
      response_types_supported: ["code"],
      grant_types_supported: ["authorization_code", "refresh_token"],
      code_challenge_methods_supported: ["S256"],
      token_endpoint_auth_methods_supported: ["none"],
      scopes_supported: ["mcp:tools", "mcp:write"],
    });
  }
  if (request.method === "POST" && path === "/register") {
    const body = JSON.parse((await readBody(request)) || "{}");
    if (!Array.isArray(body.redirect_uris) || body.redirect_uris.length === 0) {
      return json(response, 400, { error: "invalid_client_metadata" });
    }
    const clientId = id("client");
    clients.set(clientId, { redirect_uris: body.redirect_uris });
    return json(response, 201, {
      client_id: clientId,
      client_name: body.client_name,
      redirect_uris: body.redirect_uris,
    });
  }
  if (request.method === "GET" && path === "/authorize") return authorize(response, url, base);
  if (request.method === "POST" && path === "/token") return token(request, response);
  if (request.method === "POST" && path === "/mcp") return mcp(request, response, base);
  if (request.method === "GET" && path === "/mcp") {
    response.writeHead(405);
    return response.end();
  }
  if (request.method === "DELETE" && path === "/mcp") {
    response.writeHead(204);
    return response.end();
  }
  if (request.method === "POST" && path === "/test/expire") {
    accessTokens.clear();
    return json(response, 200, { expired: true });
  }
  response.writeHead(404, { "Content-Type": "text/plain" });
  response.end("not found");
});

server.listen(0, "127.0.0.1", () => {
  process.stdout.write(`listening ${server.address().port}\n`);
});

process.on("SIGTERM", () => process.exit(0));
