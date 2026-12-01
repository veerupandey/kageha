import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { api } from "../api/client";
import { ExtensionSettings } from "./ExtensionSettings";

vi.mock("../api/client", () => ({ api: vi.fn() }));
afterEach(() => { cleanup(); vi.resetAllMocks(); });

it("renders the installed plugin's fields and only sends changes", async () => {
  const profile = {
    title: "Fixture plugin", status: "configured", enabled: true, revision: 7, saved: ["token"],
    values: { title: "Saved label", local: true, region: "ca" },
    fields: [
      { key: "title", title: "Label", type: "text", options: [] },
      { key: "token", title: "API token", type: "password", options: [], required: true },
      { key: "local", title: "Local mode", type: "boolean", options: [] },
      { key: "region", title: "Region", type: "select", options: ["ca", "us"] },
    ],
  };
  vi.mocked(api).mockImplementation(async (_url, options) => {
    return options?.method === "PUT" ? { ...profile, revision: 8 } : profile;
  });
  render(<ExtensionSettings id="plugin-fixture-test" onBack={() => {}} />);
  const token = await screen.findByLabelText("API token");
  expect(token).toHaveAttribute("type", "password");
  expect(token).toHaveValue("");
  expect(token).toHaveAttribute("placeholder", "Saved · enter a replacement");
  expect(screen.getByLabelText("Label")).toHaveValue("Saved label");
  expect(screen.getByLabelText("Local mode")).toBeChecked();
  expect(screen.getByLabelText("Region")).toHaveValue("ca");
  fireEvent.change(screen.getByLabelText("Region"), { target: { value: "us" } });
  fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
  await waitFor(() => expect(api).toHaveBeenCalledWith("/api/extensions/settings/plugin-fixture-test", {
    method: "PUT", body: JSON.stringify({ revision: 7, enabled: true, values: { region: "us" } }),
  }));
  expect(await screen.findByText("Settings saved.")).toBeInTheDocument();
});

it("offers both Zoho authorization methods and shows the verified mailbox", async () => {
  const profile = { title: "Zoho Mail", enabled: true, revision: 1, status: "needs_setup", values: { region: "ca" }, saved: [], fields: [] };
  vi.mocked(api).mockImplementation(async (url, options) => {
    if (url.endsWith("/test")) return { connected: false, configured: false };
    if (options?.method === "PUT") return { ...profile, status: "configured", revision: 2,
      mailbox: { connected: true, mailboxes: [{ id: "100", label: "Fixture mailbox" }] } };
    return profile;
  });
  render(<ExtensionSettings id="zoho-mail" onBack={() => {}} />);
  expect(await screen.findByText("Needs setup")).toBeInTheDocument();
  expect(screen.getByLabelText("Zoho Authorization Code")).toHaveAttribute("type", "password");
  fireEvent.change(screen.getByLabelText("Authorization method"), { target: { value: "refresh_token" } });
  fireEvent.change(screen.getByLabelText("Zoho Client ID"), { target: { value: "fixture-id" } });
  fireEvent.change(screen.getByLabelText("Zoho Client Secret"), { target: { value: "fixture-secret" } });
  fireEvent.change(screen.getByLabelText("Zoho Refresh Token"), { target: { value: "fixture-refresh" } });
  fireEvent.click(screen.getByRole("button", { name: "Save and verify Zoho mailbox" }));
  expect(await screen.findByText("Connected")).toBeInTheDocument();
  expect(screen.getByRole("option", { name: "Fixture mailbox" })).toBeInTheDocument();
  expect(screen.getByLabelText("Zoho Refresh Token")).toHaveValue("");
});

it("opens a fresh Zoho form and posts credentials for a separate account", async () => {
  const base = "/api/extensions/settings/zoho-mail";
  const primary = { id: "zoho-mail", title: "Zoho Mail", enabled: true, revision: 1,
    status: "configured", values: { region: "ca" }, saved: ["client_id", "client_secret", "refresh_token"], fields: [] };
  const mailbox = { connected: true, mailboxes: [{ id: "200", label: "work@zoho.test" }] };
  const second = { ...primary, id: "zoho-mail-secondary", values: { region: "us" }, account_label: "work@zoho.test", mailbox };
  vi.mocked(api).mockImplementation(async (url) => {
    if (url === base) return primary;
    if (url.endsWith("/test")) return mailbox;
    if (url === base + "/accounts" || url === "/api/extensions/settings/zoho-mail-secondary") return second;
    throw new Error(`Unexpected route ${url}`);
  });
  render(<ExtensionSettings id="zoho-mail" />);
  const add = await screen.findByRole("button", { name: "Add Zoho account" });
  await waitFor(() => expect(add).toBeEnabled());
  fireEvent.click(add);
  expect(screen.getByLabelText("Zoho Client ID")).not.toHaveAttribute("placeholder");
  fireEvent.change(screen.getByLabelText("Authorization method"), { target: { value: "refresh_token" } });
  fireEvent.change(screen.getByLabelText("Zoho Client ID"), { target: { value: "second-id" } });
  fireEvent.change(screen.getByLabelText("Zoho Client Secret"), { target: { value: "second-secret" } });
  fireEvent.change(screen.getByLabelText("Zoho Refresh Token"), { target: { value: "second-refresh" } });
  fireEvent.click(screen.getByRole("button", { name: "Save and verify Zoho mailbox" }));
  await screen.findByText("Zoho Mail account connected.");
  expect(api).toHaveBeenCalledWith(base + "/accounts", { method: "POST", body: expect.any(String) });
  expect(screen.getByLabelText("Zoho Mail account")).toHaveValue(second.id);
  expect(screen.getByLabelText("Zoho Refresh Token")).toHaveValue("");
});
