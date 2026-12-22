import { platformMcp } from "../mcp/client";

export type HostnameMove = {
  deploymentId: string;
  hostname: string;
  url: string;
  changed: boolean;
  previousHostnames: string[];
  googleCallback: string;
};


export const setHostname = (deploymentId: string, name: string, expected: string) => platformMcp.call<HostnameMove>("hostname_set", { projectId: deploymentId, name, expected });

export async function readGeneratedAddress(projectId: string, deploymentId: string): Promise<string | null> {
  const { deployment } = await platformMcp.call<{ deployment: { id: string; url: string } | null }>("project_inspect", { projectId });
  return deployment?.id === deploymentId ? deployment.url : null;
}

export const hostnameLabel = (url: string) => new URL(url).hostname.split(".")[0] ?? "";

export function hostnameProblem(name: string): string {
  if (!name || name.includes(".")) return "";
  return /^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(name) ? ""
    : `${name} is not a valid name. Use letters, digits and hyphens, 1 to 63 characters, that do not start or end with a hyphen.`;
}
