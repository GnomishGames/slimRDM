import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { useAppStore } from "./appStore";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const replies = (byCommand: Record<string, unknown>) =>
  vi.mocked(invoke).mockImplementation(async (command) => {
    if (!(command in byCommand)) throw new Error(`unexpected ${command}`);
    return byCommand[command];
  });

describe("syncTailscale", () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset();
    useAppStore.setState({ connections: [], groups: [], tailscale: null });
  });

  it("reloads connections and groups when the sync changed them", async () => {
    replies({
      sync_tailscale: { state: "running", network: "home", online: { n1: true }, tags: [], changed: true },
      list_connections: [{ id: "c1" }],
      list_groups: [{ id: "g1" }],
    });
    await useAppStore.getState().syncTailscale();
    expect(useAppStore.getState().connections).toEqual([{ id: "c1" }]);
    expect(useAppStore.getState().groups).toEqual([{ id: "g1" }]);
    expect(useAppStore.getState().tailscale).toEqual({ state: "running", network: "home", online: { n1: true }, tags: [] });
  });

  it("leaves connections alone when nothing changed", async () => {
    replies({ sync_tailscale: { state: "running", network: "home", online: {}, tags: [], changed: false } });
    await useAppStore.getState().syncTailscale();
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it("stops showing devices as online when the check fails", async () => {
    useAppStore.setState({ tailscale: { state: "running", network: "home", online: { n1: true }, tags: [] } });
    vi.spyOn(console, "error").mockImplementationOnce(() => {});
    vi.mocked(invoke).mockRejectedValue("Tailscale did not respond");
    await useAppStore.getState().syncTailscale();
    expect(useAppStore.getState().tailscale).toBeNull();
  });
});
