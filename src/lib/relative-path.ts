export function isRelativePath(value: unknown): value is string {
  return typeof value === "string" && !value.includes("\\")
    && value.split("/").every((part) => part !== "" && part !== "." && part !== "..");
}
