#!/usr/bin/env node
// A tiny MCP server over stdio for the client tests. It speaks the 2026-07-28 discovery
// shape in "modern" mode, the 2025-11-25 initialize handshake in "legacy" mode, and a
// version the client does not know in "mismatch" mode.

import { createInterface } from "node:readline";

const mode = process.argv[2] ?? "modern";

// A server that writes a diagnostic on its own stderr, as real ones do.
if (mode === "stderr") process.stderr.write("server is ready\n");
// The names it was started with, so a test can see what the app let through.
if (mode === "env") process.stderr.write(JSON.stringify(Object.keys(process.env)) + "\n");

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
  {
    name: "big",
    description: "A large answer",
    inputSchema: { type: "object", properties: {} },
    annotations: { readOnlyHint: true },
  },
  {
    name: "delete",
    description: "Delete something",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string" } },
      required: ["name"],
    },
    annotations: { destructiveHint: true },
  },
];

function send(message) {
  process.stdout.write(JSON.stringify(message) + "\n");
}

const lines = createInterface({ input: process.stdin });
lines.on("line", (line) => {
  if (!line.trim()) return;
  let message;
  try {
    message = JSON.parse(line);
  } catch {
    return;
  }
  // A notification (no id) needs no answer; the client sends one after a legacy handshake.
  if (message.id === undefined) return;
  const { id, method, params } = message;
  const result = (value) => send({ jsonrpc: "2.0", id, result: value });
  const error = (code, text) => send({ jsonrpc: "2.0", id, error: { code, message: text } });

  switch (method) {
    case "server/discover":
      if (mode === "legacy") return error(-32601, "Method not found");
      if (mode === "mismatch") {
        return result({
          resultType: "complete",
          supportedVersions: ["2099-01-01"],
          capabilities: { tools: {} },
          ttlMs: 0,
          cacheScope: "private",
        });
      }
      return result({
        resultType: "complete",
        supportedVersions: ["2026-07-28"],
        capabilities: { tools: {} },
        ttlMs: 0,
        cacheScope: "private",
      });
    case "initialize":
      // A modern server has no initialize; a legacy one accepts only its own version.
      if (mode !== "legacy") return error(-32601, "This server has no initialize");
      if (!params || params.protocolVersion !== "2025-11-25") {
        return error(-32602, "unexpected protocol version");
      }
      return result({
        protocolVersion: "2025-11-25",
        capabilities: { tools: {} },
        serverInfo: { name: "legacy-test", version: "0.1.0" },
      });
    case "tools/list":
      // A server that completes the probe and then never answers the list.
      if (mode === "hang-list") return;
      // A server that lists more tools than the app accepts.
      if (mode === "many-tools") {
        return result({
          tools: Array.from({ length: 201 }, (_, index) => ({
            name: `tool_${index}`,
            description: "One of many",
            inputSchema: { type: "object", properties: {} },
          })),
        });
      }
      return result({ tools });
    case "tools/call": {
      // A server that dies while a tool runs, as a crashed process does.
      if (mode === "crash-call") process.exit(0);
      if (params && params.name === "big") {
        return result({ content: [{ type: "text", text: "x".repeat(10000) }], isError: false });
      }
      if (params && params.name === "delete") {
        const name = params.arguments ? params.arguments.name : "";
        return result({ content: [{ type: "text", text: `deleted: ${name}` }], isError: false });
      }
      const text = params && params.arguments ? params.arguments.text : "";
      return result({ content: [{ type: "text", text: `echo: ${text}` }], isError: false });
    }
    default:
      return error(-32601, "Method not found");
  }
});
