import { describe, expect, it, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { useAppStore } from "../../store/appStore";
import { Group, TailscaleStatus } from "../../types";
import { EditGroupModal } from "./EditGroupModal";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const render = (group: Partial<Group>, tailscale: TailscaleStatus | null) => {
  // Server rendering reads the store's initial state, not its current one.
  Object.assign(useAppStore.getInitialState(), { tailscale });
  return renderToStaticMarkup(
    <EditGroupModal group={{ id: "g", name: "Servers", username: "admin", ...group }} onClose={() => {}} />
  );
};

describe("Tailscale sync", () => {
  const home: TailscaleStatus = { state: "running", network: "home.ts.net", online: {}, tags: ["tag:server"] };
  const synced = { tailscaleSync: true, tailscaleNetwork: { suffix: "home.ts.net" } };

  it("names the network whose devices it adds", () => {
    expect(render(synced, home)).toContain("Adds the devices on home.ts.net, using the login above");
    expect(render({ ...synced, username: undefined }, home)).toContain("Set a username above");
  });

  it("says so when this computer is on another network", () => {
    const html = render(synced, { ...home, network: "shop.internal" });
    expect(html).toContain("Paused: this group follows home.ts.net, but this computer is on shop.internal");
  });

  it("offers the tags of the network the group follows, and keeps those already picked", () => {
    expect(render(synced, home)).toContain('aria-pressed="false" class="auth-tab">tag:server<');

    const away = { ...home, network: "shop.internal", tags: ["tag:till"] };
    const html = render({ ...synced, tailscaleTags: ["tag:nas"] }, away);
    expect(html).toContain('aria-pressed="true" class="auth-tab auth-tab--active">tag:nas<');
    expect(html).not.toContain("tag:till");
  });

  it("does not offer tags while the sync is off", () => {
    expect(render({}, home)).not.toContain("tag:server");
  });
});
