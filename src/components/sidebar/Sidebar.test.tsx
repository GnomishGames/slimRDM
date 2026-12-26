import { describe, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { useAppStore } from "../../store/appStore";
import { Connection, TailscaleStatus } from "../../types";
import { Sidebar } from "./Sidebar";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const connection = (id: string, tailscale: Connection["tailscale"]): Connection => ({
  id, label: id, host: id, port: 22, username: "", connectionType: "ssh", authType: "password",
  tags: [], createdAt: 0, tailscale,
});

const render = (conn: Connection, tailscale: TailscaleStatus | null) => {
  // Server rendering reads the store's initial state, not its current one.
  Object.assign(useAppStore.getInitialState(), { connections: [conn], tailscale });
  return renderToStaticMarkup(<Sidebar onOpenAddModal={() => {}} />);
};

describe("Tailscale status dot", () => {
  const status: TailscaleStatus = { state: "running", online: { n1: true, n2: false } };

  it("shows whether a synced device is online", () => {
    expect(render(connection("up", { nodeId: "n1" }), status)).toContain("Online in Tailscale");
    expect(render(connection("down", { nodeId: "n2" }), status)).toContain("Offline in Tailscale");
  });

  it("is left off a connection that is not a tailnet device", () => {
    // The backend sends null, not a missing field.
    const html = render(connection("plain", null), status);
    expect(html).toContain("plain");
    expect(html).not.toContain("in Tailscale");
  });

  it("is left off when the last check failed", () => {
    expect(render(connection("up", { nodeId: "n1" }), null)).not.toContain("in Tailscale");
  });
});
