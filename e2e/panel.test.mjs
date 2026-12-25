// The panel's WebDriver smoke tests (P6, task 3): every page in English and Persian, the
// reasons on disabled Buy buttons, a local chat started and stopped, and the allowance and
// activity views. See e2e/README.md for how they run and what they need.

import assert from "node:assert/strict";
import { mkdirSync } from "node:fs";
import path from "node:path";
import { test } from "node:test";

import {
  launchApp, payPass, plan, scratch, signIn, simConfig, startLocalRuntime, startSim, writeGateways,
} from "./support.mjs";

// Screenshots are evidence for a manual run, not CI output: set E2E_SCREENSHOTS to a folder.
const screenshots = process.env.E2E_SCREENSHOTS;
if (screenshots) mkdirSync(screenshots, { recursive: true });
const capture = async (driver, name) => {
  if (screenshots) await driver.screenshot(path.join(screenshots, `${name}.png`));
};

// Every panel page and its heading in both languages. Home's heading is his own name, data
// rather than a translated word.
const PAGES = {
  home: { en: "Buddy", fa: "Buddy" },
  notices: { en: "Notices", fa: "اعلان‌ها" },
  talk: { en: "Talk", fa: "گفتگو" },
  train: { en: "Train", fa: "آموزش" },
  journal: { en: "Journal", fa: "دفترچه" },
  about: { en: "What I know about you", fa: "آنچه از تو می‌دانم" },
  senses: { en: "Senses and control", fa: "حس‌ها و کنترل" },
  skills: { en: "Skills", fa: "مهارت‌ها" },
  workflows: { en: "Workflows", fa: "روال‌ها" },
  apps: { en: "Connected apps", fa: "برنامه‌های متصل" },
  models: { en: "Models", fa: "مدل‌ها" },
  account: { en: "Account", fa: "حساب" },
  settings: { en: "Settings", fa: "تنظیمات" },
};

test("every panel page opens in English and Persian", async () => {
  const temp = scratch("pages");
  let app;
  try {
    app = await launchApp(temp);
    for (const [page, titles] of Object.entries(PAGES)) {
      await app.navigate(page);
      const heading = await app.js(`return document.querySelector("h1").innerText.trim()`);
      assert.equal(heading, titles.en, `en ${page}: heading`);
      const main = await app.js(`return (document.querySelector("main") ?? document.body).innerText.trim().length`);
      assert.ok(main > 20, `en ${page}: the page has content`);
      await capture(app, `en-${page}`);
    }

    // Switch language through the Settings page, as a person does.
    await app.navigate("settings");
    const switched = await app.js(
      `const button = [...document.querySelectorAll('button[role="radio"]')].find((b) => b.textContent.trim() === "فارسی");
       if (!button) return false;
       button.click();
       return true;`,
    );
    assert.equal(switched, true, "the Persian language button exists");
    await app.waitFor(`return document.documentElement.lang === "fa" && document.documentElement.dir === "rtl"`, "the Persian right-to-left layout");

    for (const [page, titles] of Object.entries(PAGES)) {
      await app.navigate(page);
      const heading = await app.js(`return document.querySelector("h1").innerText.trim()`);
      assert.equal(heading, titles.fa, `fa ${page}: heading`);
      const main = await app.js(`return (document.querySelector("main") ?? document.body).innerText.trim().length`);
      assert.ok(main > 20, `fa ${page}: the page has content`);
      await capture(app, `fa-${page}`);
    }
  } finally {
    await app?.close();
    temp.cleanup();
  }
});

test("the account page names why Buy is disabled", async () => {
  // One plan at the owner's price, one at another price (not offered), one inactive (not
  // offered yet). Signed out, every Buy button is disabled and the page says why. Signed in,
  // the offered plan can be bought and the other two keep their own disabled reasons.
  const temp = scratch("buy");
  let sim;
  let app;
  try {
    sim = await startSim(temp.dir, simConfig({
      plans: [
        plan("cloud_pass_1m", 1, 500, true),
        plan("cloud_pass_3m", 3, 1234, true),
        plan("cloud_pass_9m", 9, 2000, false),
      ],
    }));
    await sim.control({ command: "set_token_lifetimes", access_secs: 86_400, refresh_secs: 86_400 });
    writeGateways(temp.configDir, sim.baseUrl);
    app = await launchApp(temp);
    await app.navigate("account");
    await app.waitFor(`return document.body.innerText.includes("You are not signed in.")`, "the signed-out account page");
    const signedOut = await app.js(
      `return [...document.querySelectorAll(".plans .plan")].map((row) => row.querySelector("button")?.disabled)`,
    );
    assert.ok(signedOut.length === 3 && signedOut.every(Boolean), `signed out, every Buy button is disabled: ${JSON.stringify(signedOut)}`);
    const signedOutText = await app.js(`return document.body.innerText`);
    assert.ok(!signedOutText.includes("Payment is not set up yet."), "the payment gateway is configured");
    await capture(app, "account-disabled-buy-signed-out");
    await app.close();
    app = null;

    const session = await signIn(sim.baseUrl);
    app = await launchApp(temp, {
      env: { BUDDY_ACCOUNT_ID: session.accountId, BUDDY_ACCOUNT_TOKEN: session.token },
    });
    await app.navigate("account");
    await app.waitFor(`return document.body.innerText.includes("Not offered yet")`, "the plan offers", 20_000);
    const rows = await app.js(
      `return [...document.querySelectorAll(".plans .plan")].map((row) => ({
         label: row.querySelector("div")?.innerText.trim(),
         action: row.querySelector("button")?.innerText.trim(),
         disabled: row.querySelector("button")?.disabled,
       }))`,
    );
    assert.deepEqual(rows, [
      { label: "1 month", action: "Buy", disabled: false },
      { label: "3 months", action: "Not offered", disabled: true },
      { label: "9 months", action: "Not offered yet", disabled: true },
    ]);
    await capture(app, "account-disabled-buy-signed-in");
  } finally {
    await app?.close();
    sim?.stop();
    temp.cleanup();
  }

  // With no gateways at all, the page says so instead.
  const bare = scratch("buy-bare");
  let bareApp;
  try {
    bareApp = await launchApp(bare);
    await bareApp.navigate("account");
    await bareApp.waitFor(
      `return document.body.innerText.includes("Sign-in is not set up yet.") && document.body.innerText.includes("Payment is not set up yet.")`,
      "the not-set-up account page",
    );
    const buttons = await bareApp.js(`return [...document.querySelectorAll(".plans button")].map((b) => b.disabled)`);
    assert.ok(buttons.length > 0 && buttons.every(Boolean), "every Buy button is disabled when payment is not set up");
  } finally {
    await bareApp?.close();
    bare.cleanup();
  }
});

test("a local chat starts, streams and stops", async () => {
  const temp = scratch("chat");
  let local;
  let app;
  try {
    local = await startLocalRuntime();
    app = await launchApp(temp, { env: { BUDDY_LOCAL_RUNTIME_URL: local.url } });
    await app.navigate("talk");
    // The only model is the local stub's, and the page chooses a free local model by itself.
    await app.waitFor(
      `return (() => { const s = document.querySelector('select[aria-label="Choose a model"]'); return Boolean(s && s.value.startsWith("local:")); })()`,
      "the local model to be chosen",
    );
    const typed = await app.js(
      `const area = document.querySelector("textarea");
       const set = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set;
       set.call(area, "Tell me about the park.");
       area.dispatchEvent(new Event("input", { bubbles: true }));
       return area.value;`,
    );
    assert.equal(typed, "Tell me about the park.");
    await app.waitFor(`return Boolean(document.querySelector("textarea")?.value.trim()) && !document.querySelector(".actions button")?.disabled`, "Send enabled");
    await app.clickButton("Send", ".actions button");

    await app.waitFor(`return Boolean(document.querySelector(".talk-conversation .live .answer")?.innerText.trim())`, "the answer to start streaming", 20_000);
    const first = await app.js(`return document.querySelector(".talk-conversation .live .answer").innerText`);
    assert.match(first, /Hello/);
    await app.waitFor(`return (document.querySelector(".talk-conversation .live .answer")?.innerText.length ?? 0) > ${first.length}`, "more of the answer to stream");
    const streamed = await app.js(`return document.querySelector(".talk-conversation .live .answer").innerText`);
    assert.ok(streamed.startsWith(first), "the answer grows, it is not replaced");
    assert.ok(local.requests.some((r) => r.method === "POST" && r.url === "/api/chat"), "the local runtime received the chat");

    await app.clickButton("Stop", ".actions button");
    await app.waitFor(`return !document.querySelector(".talk-conversation .live") && Boolean(document.querySelector(".talk-conversation .message.panel .answer"))`, "the stopped answer to be kept", 20_000);
    const kept = await app.js(`return [...document.querySelectorAll(".talk-conversation .message.panel .answer")].map((p) => p.innerText).join("\\n")`);
    assert.match(kept, /Hello/, "the partial answer stays after Stop");
    await app.waitFor(
      `return (() => { const stop = [...document.querySelectorAll(".actions button")].find((b) => b.innerText.trim() === "Stop"); return Boolean(stop && stop.disabled); })()`,
      "Stop to be disabled after the turn",
    );
    // The stopped stream must be closed, not left running in the runtime.
    const deadline = Date.now() + 10_000;
    while (local.aborted() === 0 && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 100));
    assert.ok(local.aborted() > 0, "the local runtime saw the stream closed when Stop was pressed");
    await capture(app, "talk-stopped");
  } finally {
    await app?.close();
    local?.stop();
    temp.cleanup();
  }
});

test("the account shows a paid pass's allowance and activity", async () => {
  const temp = scratch("pass");
  let sim;
  let app;
  try {
    sim = await startSim(temp.dir);
    await sim.control({ command: "set_token_lifetimes", access_secs: 86_400, refresh_secs: 86_400 });
    const session = await signIn(sim.baseUrl);
    writeGateways(temp.configDir, sim.baseUrl);
    await payPass(sim, session, "cloud_pass_1m");
    app = await launchApp(temp, {
      env: { BUDDY_ACCOUNT_ID: session.accountId, BUDDY_ACCOUNT_TOKEN: session.token },
    });
    await app.navigate("account");
    await app.waitFor(
      `return document.body.innerText.includes("Active,") && document.body.innerText.includes("% of the allowance used")`,
      "the pass and its allowance",
      20_000,
    );
    const text = await app.js(`return document.body.innerText`);
    assert.match(text, /Active, .+ left/, "the pass reads active with time left");
    assert.match(text, /0% of the allowance used/, "the allowance share is shown");
    assert.match(text, /resets on /, "the allowance reset date is shown");
    assert.ok(!text.includes("Pass status unknown"), "the pass is known, not unknown");
    await app.waitFor(`return document.body.innerText.includes("Cloud pass purchase")`, "the pass purchase in the activity list", 15_000);
    const activity = await app.js(`return [...document.querySelectorAll(".activity li")].map((li) => li.innerText.trim())`);
    assert.ok(activity.some((row) => row.includes("Cloud pass purchase")), "an activity row for the pass purchase");
    await capture(app, "account-pass-allowance-activity");
  } finally {
    await app?.close();
    sim?.stop();
    temp.cleanup();
  }
});
