import { describe, expect, it } from "vitest";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import McpApproval from "./McpApproval.vue";

const CALL = {
  id: "call-1",
  server: "calendar",
  tool: "delete_event",
  description: "Delete an event",
  arguments: { event: "standup" },
  destructive: true,
};

describe("MCP approval card", () => {
  it("shows the server, tool, untrusted description and arguments before anything runs", async () => {
    const wrapper = await mountSuspended(McpApproval, { props: { call: CALL, busy: false } });
    expect(wrapper.text()).toContain("calendar wants to use its tool delete_event.");
    expect(wrapper.text()).toContain("The description comes from that app, not from Golden Retriever:");
    expect(wrapper.text()).toContain("Delete an event");
    expect(wrapper.text()).toContain("This tool can change things on this computer. Every call is confirmed.");
    expect(wrapper.find("pre").text()).toContain('"event": "standup"');

    const buttons = wrapper.findAll("button");
    expect(buttons.map((button) => button.text())).toEqual(["Allow once", "Deny"]);
    await buttons[0]!.trigger("click");
    await buttons[1]!.trigger("click");
    expect(wrapper.emitted("answer")).toEqual([[true], [false]]);
  });

  it("leaves out the destructive warning for a read-only ask and disables answers while busy", async () => {
    const wrapper = await mountSuspended(McpApproval, {
      props: { call: { ...CALL, tool: "search", description: null, destructive: false }, busy: true },
    });
    expect(wrapper.text()).toContain("calendar wants to use its tool search.");
    expect(wrapper.text()).not.toContain("Every call is confirmed.");
    expect(wrapper.text()).not.toContain("The description comes from");
    for (const button of wrapper.findAll("button")) {
      expect((button.element as HTMLButtonElement).disabled).toBe(true);
    }
  });
});
