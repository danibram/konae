import type { AppSettings } from "../../src/lib/app-folder";

export const showcaseSettings = {
  starter: {
    visibility: "public",
    signupPolicy: { mode: "open", allowlist: [] },
    modules: { auth: { on: true }, actions: { on: true }, files: { on: true }, http: { on: true }, calls: { on: true } },
  },
  booking: {
    visibility: "public",
    signupPolicy: { mode: "allowlist", allowlist: ["@office.example"] },
    modules: { auth: { on: true }, actions: { on: true }, http: { on: true } },
  },
  club: {
    visibility: "private",
    signupPolicy: { mode: "invitation", allowlist: [] },
    modules: { auth: { on: true }, actions: { on: true }, files: { on: true } },
  },
  habits: {
    visibility: "public",
    signupPolicy: { mode: "open", allowlist: [] },
    modules: { auth: { on: true }, actions: { on: true }, http: { on: true } },
  },
} satisfies Record<string, Pick<AppSettings, "visibility" | "signupPolicy" | "modules">>;
