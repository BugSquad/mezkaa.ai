export type PlatformId = "trello" | "jira" | "clickup" | "asana" | "figma" | "zeplin";
export type PlatformCategory = "Task Management" | "Design";

export interface CredentialField {
  key: string;
  label: string;
  placeholder: string;
}

export interface Platform {
  id: PlatformId;
  name: string;
  category: PlatformCategory;
  kind: "trello" | "credential";
  fields?: CredentialField[]; // required when kind === "credential"
}

export const CATEGORIES: PlatformCategory[] = ["Task Management", "Design"];

export const PLATFORMS: Platform[] = [
  { id: "trello", name: "Trello", category: "Task Management", kind: "trello" },
  {
    id: "jira", name: "Jira", category: "Task Management", kind: "credential",
    fields: [
      { key: "email", label: "Account email", placeholder: "you@company.com" },
      { key: "api_token", label: "API token", placeholder: "Atlassian API token" },
      { key: "site_url", label: "Site URL", placeholder: "https://your-org.atlassian.net" },
    ],
  },
  {
    id: "clickup", name: "ClickUp", category: "Task Management", kind: "credential",
    fields: [{ key: "token", label: "API token", placeholder: "pk_…" }],
  },
  {
    id: "asana", name: "Asana", category: "Task Management", kind: "credential",
    fields: [{ key: "token", label: "Personal access token", placeholder: "Asana PAT" }],
  },
  {
    id: "figma", name: "Figma", category: "Design", kind: "credential",
    fields: [{ key: "token", label: "Personal access token", placeholder: "figd_…" }],
  },
  {
    id: "zeplin", name: "Zeplin", category: "Design", kind: "credential",
    fields: [{ key: "token", label: "Personal access token", placeholder: "Zeplin PAT" }],
  },
];
