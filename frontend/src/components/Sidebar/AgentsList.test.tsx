import "@testing-library/jest-dom/vitest";
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import type { AgentPersona } from "../../api/types";
import { AgentsList } from "./AgentsList";

function persona(overrides: Partial<AgentPersona> = {}): AgentPersona {
  return {
    schema_version: 1,
    id: "matcha-expert",
    name: "Matcha Expert",
    avatar: "🍵",
    builtin: false,
    ...overrides,
  };
}

describe("AgentsList Hyperagent-style selection", () => {
  afterEach(() => {
    cleanup();
  });

  it("clicking a persona row selects that agent", () => {
    const onSelectPersona = vi.fn();
    render(
      <AgentsList
        agents={[]}
        onSelect={vi.fn()}
        personas={[persona({ id: "main", name: "Default", builtin: true }), persona()]}
        activePersonaId="main"
        onSelectPersona={onSelectPersona}
      />,
    );

    fireEvent.click(screen.getByTitle("Matcha Expert"));
    expect(onSelectPersona).toHaveBeenCalledWith(
      expect.objectContaining({ id: "matcha-expert", name: "Matcha Expert" }),
    );
  });

  it("marks the active persona row and shows configure on Default", () => {
    render(
      <AgentsList
        agents={[]}
        onSelect={vi.fn()}
        personas={[
          persona({ id: "main", name: "Default", avatar: "", builtin: true }),
          persona(),
        ]}
        activePersonaId="matcha-expert"
        onEditPersona={vi.fn()}
      />,
    );

    expect(screen.getByTitle("Matcha Expert").closest(".ka-sidebar-item")).toHaveClass("active");
    expect(screen.getByRole("button", { name: "Edit Default" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Edit Matcha Expert" })).toBeInTheDocument();
  });

  it("shows a grouped team once and keeps its specialists available to open or edit", () => {
    const researcher = persona({ id: "investment-researcher", name: "Investment Researcher" });
    const reviewer = persona({ id: "investment-risk-reviewer", name: "Investment Risk Reviewer" });
    const desk = { id: "investment-desk", name: "Investment Desk", agents: [researcher.id, reviewer.id], mode: "coordinate", group_members: true };
    const onSelectTeam = vi.fn();
    const onSelectPersona = vi.fn();
    const onEditPersona = vi.fn();
    render(<AgentsList agents={[]} onSelect={vi.fn()} personas={[researcher, reviewer, persona()]}
      teams={[desk]} onSelectTeam={onSelectTeam} onSelectPersona={onSelectPersona} onEditPersona={onEditPersona} />);

    const standalone = within(screen.getByRole("region", { name: "Agents" }));
    expect(standalone.getByRole("button", { name: "Matcha Expert" })).toBeVisible();
    expect(screen.queryByRole("button", { name: researcher.name })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: desk.name }));
    expect(onSelectTeam).toHaveBeenCalledWith(desk);

    const disclosure = screen.getByRole("button", { name: `${desk.name} members` });
    expect(disclosure).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(disclosure);
    const members = within(screen.getByRole("list", { name: `${desk.name} members` }));
    fireEvent.click(members.getByRole("button", { name: researcher.name }));
    fireEvent.click(members.getByRole("button", { name: `Edit ${reviewer.name}` }));
    expect(onSelectPersona).toHaveBeenCalledWith(researcher);
    expect(onEditPersona).toHaveBeenCalledWith(reviewer);
    expect(standalone.queryByRole("button", { name: researcher.name })).toBeNull();
  });
});
