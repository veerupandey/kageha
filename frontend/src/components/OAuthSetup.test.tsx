import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { api } from "../api/client";
import { GoogleOAuthSetup } from "./GoogleOAuthSetup";
import { LinkedInOAuthSetup } from "./LinkedInOAuthSetup";

vi.mock("../api/client", () => ({ api: vi.fn() }));

afterEach(() => {
  cleanup();
  vi.mocked(api).mockReset();
});

it.each([
  {
    label: "Google",
    Setup: GoogleOAuthSetup,
    integration: "gmail",
    oldId: "old.apps.googleusercontent.com",
    newId: "new.apps.googleusercontent.com",
    providerSettings: {},
  },
  {
    label: "LinkedIn",
    Setup: LinkedInOAuthSetup,
    integration: "linkedin",
    oldId: "oldclient",
    newId: "newclient",
    providerSettings: { publish: false, api_version: "202609" },
  },
])("saves $label setup, clears the secret, and refreshes connection state", async ({
  label, Setup, integration, oldId, newId, providerSettings,
}) => {
  const route = `/api/integrations/${integration}`;
  const redirectUri = `https://agent.example${route}/callback`;
  vi.mocked(api).mockResolvedValueOnce({
    client_id: oldId,
    secret_configured: true,
    redirect_uri: redirectUri,
    ...providerSettings,
  });
  vi.mocked(api).mockResolvedValueOnce({ client_id: newId, secret_configured: true, configured: true });
  const saved = vi.fn().mockResolvedValue(undefined);
  render(<Setup onSaved={saved} />);
  await screen.findByDisplayValue(oldId);

  const id = screen.getByLabelText(`${label} Client ID`);
  const secret = screen.getByLabelText(`${label} Client Secret`);
  fireEvent.change(id, { target: { value: newId } });
  fireEvent.change(secret, { target: { value: "secret-value" } });
  fireEvent.click(screen.getByRole("button", { name: `Save ${label} setup` }));

  await screen.findByText(/no restart needed/);
  expect(saved).toHaveBeenCalledOnce();
  expect(screen.getByLabelText(`${label} Client Secret`)).toHaveValue("");
  expect(api).toHaveBeenLastCalledWith(`${route}/setup`, {
    method: "PUT",
    body: JSON.stringify({
      client_id: newId,
      client_secret: "secret-value",
      redirect_uri: redirectUri,
      ...providerSettings,
    }),
  });
});
