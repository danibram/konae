import { expect, test } from "bun:test";
import { whoReads } from "./PublishedUploads";

test("says who can open each published upload", () => {
  expect(whoReads({ visibility: "public" }, "public")).toBe("Anyone with its link");
  expect(whoReads({ visibility: "public" }, "private")).toBe("Anyone with an account");
  expect(whoReads({ visibility: "app-users" }, "public")).toBe("Anyone with an account");
  expect(whoReads({ visibility: "private" }, "public")).toBe("Only the person who uploaded it");
  expect(whoReads({ visibility: "destination", destination: "invoices" }, "public")).toBe("People allowed by invoices");
});
