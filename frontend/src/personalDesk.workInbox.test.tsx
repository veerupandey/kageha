import "@testing-library/jest-dom/vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { WorkInbox } from "../personal/WorkInbox";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("links to the original browser and exact report and retains status during an outage", async () => {
  const sha256 = "a".repeat(64);
  const response = {
    attention: [{id:"handoff",session:"original",title:"Collect sources",detail:"Sign in again",kind:"browser"}],
    results: [{id:"report",session:"scheduled-report",title:"Research briefing",channel:"imessage",
      delivery:"uncertain",files:[{path:"workspace/outputs/Research PDF.pdf",sha256}]}],
    phone_available:true,
  };
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json(response))
    .mockResolvedValueOnce(new Response(null,{status:503}))
    .mockResolvedValueOnce(Response.json({
      ...response, attention:[], results:response.results.map(item => ({
        ...item,delivery:"delivered", files:item.files.map(file => ({...file,sha256:null})),
      })),
    }));
  vi.stubGlobal("fetch",fetch);
  render(<WorkInbox paired openWorkspace={vi.fn()} />);
  expect(await screen.findByRole("link",{name:"Open browser"}))
    .toHaveAttribute("href","/workspace?session=original&surface=browser");
  expect(screen.getByRole("link",{name:"Research PDF.pdf"})).toHaveAttribute("href",
    "/api/sessions/scheduled-report/files/workspace/outputs/Research%20PDF.pdf?sha256=" + sha256);
  expect(screen.getByText("iMessage · Delivery unknown")).toBeVisible();
  fireEvent.click(screen.getByRole("button",{name:"Refresh"}));
  expect(await screen.findByText(/Showing the last available status/)).toBeVisible();
  expect(screen.getByText("iMessage · Delivery unknown")).toBeVisible();
  fireEvent.click(screen.getByRole("button",{name:"Refresh"}));
  expect(await screen.findByText("iMessage · Delivered")).toBeVisible();
  expect(screen.getByText("Research PDF.pdf · Saved version unavailable")).toBeVisible();
  expect(screen.queryByRole("link",{name:"Research PDF.pdf"})).not.toBeInTheDocument();
  expect(screen.queryByRole("link",{name:"Open browser"})).not.toBeInTheDocument();
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(3));
  expect(fetch.mock.calls.every(([url, options]) =>
    url === "/api/work-inbox" && !options.method && !options.body)).toBe(true);
});

it("does not request owner work before pairing this device", () => {
  const fetch = vi.fn();
  const openWorkspace = vi.fn();
  vi.stubGlobal("fetch",fetch);
  render(<WorkInbox paired={false} openWorkspace={openWorkspace} />);
  expect(fetch).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button",{name:"Pair workspace"}));
  expect(openWorkspace).toHaveBeenCalledOnce();
});
