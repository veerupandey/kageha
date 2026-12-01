import type { AgentTeam } from "../api/types";

export function groupedTeamMemberIds(teams: AgentTeam[]): Set<string> {
  return new Set(teams.filter((team) => team.group_members === true).flatMap((team) => team.agents));
}
