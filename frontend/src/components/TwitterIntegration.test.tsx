import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { api } from "../api/client";
import { ExtensionSettings, InstalledExtensionConnections } from "./ExtensionSettings";

vi.mock("../api/client", () => ({ api: vi.fn() }));
const base = "/api/integrations/twitter";

beforeEach(() => vi.resetAllMocks());

it("opens X settings from the extensions list and keeps a saved secret masked", async () => {
  vi.mocked(api).mockImplementation(async path => {
    if (path === "/api/extensions/settings") return { extensions: [
      { id: "twitter", title: "X (Twitter)", kind: "standalone", enabled: false },
    ] };
    if (path === base + "/setup") return {
      client_id: "fixture", redirect_uri: "", configured: true, secret_configured: true, revision: 4,
    };
    if (path === base) return { connected: false };
    throw Error("Unexpected API call");
  });
  const open = vi.fn();
  render(<InstalledExtensionConnections onConfigure={open} />);
  fireEvent.click(await screen.findByRole("button", { name: "Configure X (Twitter)" }));
  expect(open).toHaveBeenCalledWith("twitter");
  render(<ExtensionSettings id="twitter" onBack={() => {}} />);
  await waitFor(() => expect(screen.getByLabelText("OAuth 2.0 Client ID")).toHaveValue("fixture"));
  expect(screen.getByLabelText(/Client secret/)).toHaveValue("");
  expect(screen.getByLabelText("Callback URL")).toHaveValue(window.location.origin + base + "/callback");
});

it("starts authorization and renders the provider link", async () => {
  vi.mocked(api).mockImplementation(async path => {
    if (path === base + "/setup") return {
      client_id: "fixture", redirect_uri: "", configured: true, secret_configured: false, revision: 1,
    };
    if (path === base) return { connected: false, pending: true };
    if (path === base + "/connect") return { authorization_url: "https://x.com/i/oauth2/authorize?state=fixture" };
    throw Error("Unexpected API call");
  });
  render(<ExtensionSettings id="twitter" />);
  const connect = await screen.findByRole("button", { name: "Connect X" });
  await waitFor(() => expect(connect).toBeEnabled());
  fireEvent.click(connect);
  expect(await screen.findByRole("link", { name: "Continue at X" })).toHaveAttribute("href", "https://x.com/i/oauth2/authorize?state=fixture");
});
