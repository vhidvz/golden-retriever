// Shared harness for the panel's WebDriver smoke tests (P6, task 3). Plain Node: the standard
// library only, no dependency to install.
//
// Each test starts the real app through tauri-driver with a scratch data folder and config
// folder, so it never touches the person's own dog. The simulator (gateway-sim) and a small
// local runtime stub are started in this process and named to the app through its own
// environment overrides.

import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(fileURLToPath(new URL("..", import.meta.url)));
const exe = process.platform === "win32" ? ".exe" : "";

export const appBinary = process.env.GOLDEN_RETRIEVER_APP ?? path.join(root, "target", "debug", `golden-retriever${exe}`);
export const simBinary = process.env.GATEWAY_SIM ?? path.join(root, "target", "debug", `gateway-sim${exe}`);
const tauriDriver = process.env.TAURI_DRIVER ?? "tauri-driver";
const nativeDriver = process.env.TAURI_NATIVE_DRIVER;

const BUILD_HINT = "Build them first from the repository root:\n"
  + "  cargo build -p golden-retriever --features tauri/custom-protocol --locked\n"
  + "  cargo build -p gateway-sim --locked";

function requireBinary(file, label) {
  if (!existsSync(file)) throw new Error(`${label} is missing at ${file}. ${BUILD_HINT}`);
}

/** A scratch data folder, config folder and temporary directory for one test. */
export function scratch(tag) {
  const dir = mkdtempSync(path.join(tmpdir(), `gr-e2e-${tag}-`));
  const dataDir = path.join(dir, "data");
  const configDir = path.join(dir, "config");
  mkdirSync(dataDir, { recursive: true });
  mkdirSync(configDir, { recursive: true });
  const cleanup = () => rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  return { dir, dataDir, configDir, cleanup };
}

// --- The simulator (the shared server's test stand-in) -----------------------------------

export function plan(key, months, priceCents, active = true) {
  return { key, months, price_cents: priceCents, currency: "usd", lookup_key: key, active };
}

export function model(publicId, route, completionRate) {
  return {
    public_id: publicId, display_name: publicId, route, offered: true,
    allowed_operations: ["chat"], max_output_tokens: 100, context_length: 8192,
    prompt_rate_micro_per_mtok: 0, completion_rate_micro_per_mtok: completionRate,
    supported_parameters: ["tools"], restricted_regions: [],
  };
}

/** The scenario suite's sim configuration: the owner's three plans and four models. */
export function simConfig({ plans, catalog } = {}) {
  return {
    plans: plans ?? [plan("cloud_pass_1m", 1, 500), plan("cloud_pass_3m", 3, 1000), plan("cloud_pass_9m", 9, 2000)],
    catalog: catalog ?? [
      model("companion-metered", "metered", 1_000_000),
      model("companion-pass", "time_pass", 1_000_000),
    ],
    settings: {
      currency: "usd", allowance_limit_micro: 10_000_000, pass_model_ceiling_micro_usd_per_mtok: 10_000_000,
      allowance_window_secs: 30 * 24 * 60 * 60, top_up_min_cents: 500, top_up_max_cents: 50_000,
      webhook_tolerance_secs: 300, publisher_share_bp: 7_500, price_margin_bp: 3_000,
      reservation_ttl_secs: 300, requests_per_minute: 120, max_concurrent_per_account: 8,
      max_concurrent_per_buddy: 32, daily_spend_cap_micro: null, monthly_spend_cap_micro: null,
      processor_fee_bp: 300, processor_fee_fixed_cents: 30, webhook_secrets: ["sim_test_webhook_secret"],
      checkout_session_ttl_secs: 24 * 60 * 60, top_up_product: "prod_credit_top_up",
      identity_client_id: "golden-retriever-desktop", identity_account_id: "account-sim-1",
      identity_buddy_id: "golden-retriever", identity_access_ttl_secs: 3_600,
      identity_refresh_ttl_secs: 30 * 24 * 60 * 60,
    },
  };
}

export async function startSim(dir, config = simConfig()) {
  requireBinary(simBinary, "gateway-sim");
  const file = path.join(dir, "sim.json");
  writeFileSync(file, JSON.stringify(config));
  const proc = spawn(simBinary, ["--config", file], { stdio: ["ignore", "pipe", "pipe"] });
  let out = "";
  let err = "";
  proc.stderr.on("data", (chunk) => (err += chunk));
  const baseUrl = await new Promise((resolve, reject) => {
    let settled = false;
    const finish = (fn, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      fn(value);
    };
    const timer = setTimeout(() => finish(reject, new Error(`gateway-sim did not start: ${err}`)), 15_000);
    proc.stdout.on("data", (chunk) => {
      out += chunk;
      const found = out.match(/gateway-sim listening on (http:\/\/[^\s]+)/);
      // The printed URL carries the root's trailing slash; every path below joins with one.
      if (found) finish(resolve, found[1].replace(/\/$/, ""));
    });
    proc.once("error", (error) => finish(reject, error));
    proc.once("exit", (code) => finish(reject, new Error(`gateway-sim exited with ${code}: ${err}`)));
  });
  const control = async (command) => {
    const response = await fetch(`${baseUrl}/sim/control`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(command),
    });
    if (!response.ok) throw new Error(`sim control ${command.command} failed: ${response.status} ${await response.text()}`);
    const text = await response.text();
    return text ? JSON.parse(text) : null;
  };
  return {
    baseUrl,
    control,
    stop: () => {
      proc.kill();
      proc.stdout.destroy();
      proc.stderr.destroy();
    },
  };
}

/** Signs the sim's one test account in through its identity service, as the app does. */
export async function signIn(baseUrl) {
  const verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
  const challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
  const redirect = "http://127.0.0.1:45123/callback";
  const state = "e2e-state";
  const authorize = new URL(`${baseUrl}/id/authorize`);
  authorize.search = new URLSearchParams({
    response_type: "code", client_id: "golden-retriever-desktop", redirect_uri: redirect,
    state, code_challenge: challenge, code_challenge_method: "S256", scope: "openid offline_access",
  }).toString();
  const approved = await fetch(authorize, { redirect: "manual" });
  if (approved.status !== 302) throw new Error(`the sim did not approve the test account (${approved.status})`);
  const code = new URL(approved.headers.get("location")).searchParams.get("code");
  if (!code) throw new Error("the sim's redirect carries no code");
  const tokenResponse = await fetch(`${baseUrl}/id/token`, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body: new URLSearchParams({
      grant_type: "authorization_code", code, redirect_uri: redirect,
      client_id: "golden-retriever-desktop", code_verifier: verifier,
    }).toString(),
  });
  if (!tokenResponse.ok) throw new Error(`the sim refused the token exchange (${tokenResponse.status})`);
  const body = await tokenResponse.json();
  return { accountId: "account-sim-1", token: body.access_token };
}

/** Writes gateways.json as the person's setup would: the sim's loopback URLs. */
export function writeGateways(configDir, baseUrl) {
  const settings = {
    model_gateway: { base_url: `${baseUrl}/models/v1`, contract: "v1" },
    payment_gateway: {
      base_url: `${baseUrl}/pay`, api_version: "2026-11-18.endive",
      success_url: "https://pay.buddy.app/done", cancel_url: "https://pay.buddy.app/cancelled",
      currency: "USD", top_up_min_cents: 500, top_up_max_cents: 50_000,
    },
    identity: { issuer: `${baseUrl}/id`, client_id: "golden-retriever-desktop" },
  };
  writeFileSync(path.join(configDir, "gateways.json"), JSON.stringify(settings, null, 2));
}

/**
 * Creates a checkout for a pass on the sim directly and pays it, so the app's next read sees
 * an active pass and its activity row. The app's own Buy path is not used: its one side
 * effect is opening the system browser on the checkout page.
 */
export async function payPass(sim, session, planKey = "cloud_pass_1m") {
  const fields = new URLSearchParams({
    mode: "payment", client_reference_id: session.accountId,
    success_url: "https://pay.buddy.app/done", cancel_url: "https://pay.buddy.app/cancelled",
    "metadata[attempt]": `e2e-${Date.now()}`, "line_items[0][quantity]": "1",
    "line_items[0][price]": `price_${planKey}`, "metadata[purchase]": "time_pass", "metadata[plan]": planKey,
  });
  const created = await fetch(`${sim.baseUrl}/pay/v1/checkout/sessions`, {
    method: "POST",
    headers: {
      authorization: `Bearer ${session.token}`, "stripe-version": "2026-11-18.endive",
      "idempotency-key": `e2e-pass-${Date.now()}`, "content-type": "application/x-www-form-urlencoded",
    },
    body: fields.toString(),
  });
  const sessionJson = await created.json();
  if (!created.ok || !sessionJson.id) throw new Error(`checkout creation failed: ${created.status} ${JSON.stringify(sessionJson)}`);
  await sim.control({ command: "pay", session_id: sessionJson.id });
  return sessionJson.id;
}

// --- A local runtime stub speaking the runtime's NDJSON chat stream ------------------------

export async function startLocalRuntime() {
  const requests = [];
  let aborted = 0;
  const answer = ["Hello", " from", " the", " local", " stub."];
  const server = createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      requests.push({ method: req.method, url: req.url, body });
      const json = (value) => {
        res.writeHead(200, { "content-type": "application/json" });
        res.end(JSON.stringify(value));
      };
      if (req.method === "GET" && req.url === "/api/version") return json({ version: "0.40.21" });
      if (req.method === "GET" && req.url === "/api/tags") {
        return json({ models: [{ name: "gemma4:e4b", size: 6_600_000_000, details: { family: "gemma", parameter_size: "4B", quantization_level: "Q4_K_M" } }] });
      }
      if (req.method === "POST" && req.url === "/api/show") return json({ capabilities: ["completion", "tools"] });
      if (req.method === "POST" && req.url === "/api/pull") return json({ status: "success" });
      if (req.method === "DELETE" && req.url === "/api/delete") return json({ status: "success" });
      if (req.method === "POST" && req.url === "/api/chat") return chat(req, res, body);
      res.writeHead(404, { "content-type": "application/json" });
      res.end(JSON.stringify({ error: "not found" }));
    });
  });

  // One stream that keeps sending for minutes unless the app stops it: a Stop test needs a
  // response still open to abort, and an abort is visible here as a close before the end.
  function chat(req, res, body) {
    let parsed = {};
    try { parsed = JSON.parse(body); } catch {}
    if (parsed.stream === false) {
      const line = JSON.stringify({ message: { role: "assistant", content: answer.join("") }, done: true });
      res.writeHead(200, { "content-type": "application/x-ndjson" });
      res.end(`${line}\n`);
      return;
    }
    res.writeHead(200, { "content-type": "application/x-ndjson", "cache-control": "no-cache" });
    let index = 0;
    let timer;
    const stop = () => {
      if (timer) clearInterval(timer);
      timer = undefined;
    };
    res.on("close", () => {
      if (!res.writableFinished) aborted += 1;
      stop();
    });
    const send = () => {
      if (res.writableEnded || res.destroyed) return stop();
      if (index < answer.length) {
        res.write(`${JSON.stringify({ message: { role: "assistant", content: answer[index] }, done: false })}\n`);
        index += 1;
        return;
      }
      if (index < 1_000) {
        res.write(`${JSON.stringify({ message: { role: "assistant", content: "." }, done: false })}\n`);
        index += 1;
        return;
      }
      res.write(`${JSON.stringify({ message: { role: "assistant", content: "" }, done: true, done_reason: "stop", prompt_eval_count: 10, eval_count: answer.length })}\n`);
      res.end();
      stop();
    };
    send();
    timer = setInterval(send, 150);
  }

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  return {
    url: `http://127.0.0.1:${port}`,
    requests,
    aborted: () => aborted,
    stop: () => {
      server.closeAllConnections?.();
      server.close();
    },
  };
}

// --- Driving the app through tauri-driver --------------------------------------------------

const ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf";

export async function launchApp(scratchInfo, { env = {} } = {}) {
  requireBinary(appBinary, "the app binary");
  const port = 4444;
  const args = [];
  if (nativeDriver) args.push("--native-driver", nativeDriver);

  // Every BUDDY_* the person's own shell might carry is cleared before this test's values go
  // in, so a developer session or gateways file outside the test can never leak into it.
  const childEnv = { ...process.env };
  for (const key of Object.keys(childEnv)) if (key.startsWith("BUDDY_")) delete childEnv[key];
  Object.assign(
    childEnv,
    {
      BUDDY_DATA_DIR: scratchInfo.dataDir,
      BUDDY_CONFIG_DIR: scratchInfo.configDir,
      // Never the person's own Ollama at the default address: a closed loopback port, unless
      // the test names its own stub runtime.
      BUDDY_LOCAL_RUNTIME_URL: "http://127.0.0.1:9",
    },
    env,
  );

  const proc = spawn(tauriDriver, args, { env: childEnv, stdio: ["ignore", "pipe", "pipe"] });
  let driverLog = "";
  proc.stdout.on("data", (chunk) => (driverLog += chunk));
  proc.stderr.on("data", (chunk) => (driverLog += chunk));
  let spawnError = null;
  proc.once("error", (error) => (spawnError = error));

  const base = `http://127.0.0.1:${port}`;
  let sessionId = null;
  try {
    const deadline = Date.now() + 20_000;
    for (;;) {
      if (spawnError) throw new Error(`tauri-driver could not start (${spawnError.message}). Install it and put it on PATH, or set TAURI_DRIVER.`);
      try {
        const response = await fetch(`${base}/status`);
        if (response.ok) break;
      } catch {}
      if (Date.now() > deadline) throw new Error("tauri-driver did not answer /status in 20 s");
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
    const created = await fetch(`${base}/session`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ capabilities: { alwaysMatch: { browserName: "wry", "tauri:options": { application: appBinary } } } }),
    });
    const createdJson = await created.json();
    sessionId = createdJson.value?.sessionId;
    if (!sessionId) throw new Error(`no WebDriver session: ${JSON.stringify(createdJson).slice(0, 500)}`);
  } catch (error) {
    proc.kill();
    throw new Error(`${error.message}\n--- tauri-driver output ---\n${driverLog.slice(-2000)}`);
  }

  const call = async (method, suffix, body) => {
    const response = await fetch(`${base}/session/${sessionId}${suffix}`, {
      method,
      headers: body === undefined ? undefined : { "content-type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const data = await response.json().catch(() => ({}));
    if (!response.ok) {
      const message = data.value?.message ?? JSON.stringify(data).slice(0, 300);
      throw new Error(`WebDriver ${method} ${suffix}: ${message}`);
    }
    return data.value;
  };

  const driver = {
    port,
    sessionId,
    /** Runs a script in the panel and returns its value. DOM elements come back as references. */
    js: (script, ...args) => call("POST", "/execute/sync", { script, args }),
    async waitFor(script, label, timeout = 15_000) {
      const deadline = Date.now() + timeout;
      let last;
      for (;;) {
        try {
          last = await driver.js(script);
          if (last) return last;
        } catch (error) {
          last = error.message;
        }
        if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}; last: ${JSON.stringify(last)}\n--- tauri-driver output ---\n${driverLog.slice(-2000)}`);
        await new Promise((resolve) => setTimeout(resolve, 150));
      }
    },
    async clickElement(element, label = "element") {
      const id = element?.[ELEMENT_KEY];
      if (!id) throw new Error(`no element for ${label}`);
      await call("POST", `/element/${id}/click`, {});
    },
    /** Clicks the first visible button whose trimmed text is `text`, optionally inside `scope`. */
    async clickButton(text, scope = "button") {
      const element = await driver.js(
        `const scope = arguments[0], text = arguments[1];
         const found = [...document.querySelectorAll(scope)].find((b) => b.innerText.trim() === text && !b.disabled);
         return found ?? null;`,
        scope, text,
      );
      if (!element) throw new Error(`no enabled "${text}" among ${scope}`);
      const label = typeof element === "object" && ELEMENT_KEY in element ? `button "${text}"` : text;
      await driver.clickElement(element, label);
    },
    async navigate(page) {
      const name = page === "home" ? "" : page;
      const clicked = await driver.js(
        `const link = document.querySelector('nav a[href$="#/${name}"]');
         if (!link) return false;
         link.click();
         return true;`,
      );
      if (!clicked) throw new Error(`no navigation link for ${page}`);
      await driver.waitFor(
        `return Boolean(document.querySelector('nav a[href$="#/${name}"][aria-current="page"]')) && (document.querySelector("h1")?.innerText.trim().length ?? 0) > 0`,
        `the ${page} page`,
      );
      // Give the page's first data read a moment to settle so a capture or check sees it.
      await new Promise((resolve) => setTimeout(resolve, 300));
    },
    async screenshot(file) {
      const encoded = await call("GET", "/screenshot");
      writeFileSync(file, Buffer.from(encoded, "base64"));
    },
    async close() {
      try { await call("DELETE", ""); } catch {}
      sessionId = null;
      await new Promise((resolve) => {
        if (proc.exitCode !== null) return resolve();
        const timer = setTimeout(() => { proc.kill(); resolve(); }, 5_000);
        proc.once("exit", () => { clearTimeout(timer); resolve(); });
      });
      proc.kill();
    },
  };

  await driver.waitFor(`return document.readyState === "complete" && Boolean(document.querySelector("nav"))`, "the panel to open", 30_000);
  return driver;
}
