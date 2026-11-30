import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "bun:test";
import { ftpsWriteThenReadBack, type FtpsCredentialList } from "../deployments/client";
import { FtpsTransportNotice, IntegrationsView } from "./IntegrationsView";

describe("FTPS integrations", () => {
  test("shows device credential controls only for a published app", () => {
    const html = renderToStaticMarkup(<IntegrationsView projectId="app" deploymentId="deployment" deploymentUrl="https://app.example" />);
    expect(html).toContain("FTP / FTPS device credentials");
    expect(html).toContain("Konae shows each password once.");
    expect(html).toContain("Loading FTP / FTPS credentials");
  });

  test("does not show device credential controls before publishing", () => {
    const html = renderToStaticMarkup(<IntegrationsView projectId="app" />);
    expect(html).not.toContain("FTP / FTPS device credentials");
  });

  test("keeps the one-time password before reading back the credential list", async () => {
    const order: string[] = [];
    const saved = { password: "one-time-secret" };
    const listed: FtpsCredentialList = { destinations: {}, credentials: [] };
    const result = await ftpsWriteThenReadBack(
      async () => { order.push("write"); return saved; },
      (value) => { expect(value).toBe(saved); order.push("retain-secret"); },
      async () => { order.push("read-back"); return listed; },
    );
    expect(order).toEqual(["write", "retain-secret", "read-back"]);
    expect(result).toBe(listed);
  });
});

test("FTP-only connection instructions do not advertise FTPS", () => {
  const html = renderToStaticMarkup(<FtpsTransportNotice connection={{ transport: "plain-allowed", tlsAvailable: false, plainFtpAvailable: true, available: true }} />);
  expect(html).toContain("FTPS is unavailable on this installation.");
  expect(html).toContain("Unencrypted FTP is available for this destination.");
  expect(html).not.toContain("Explicit FTPS is available.");
});

test("a required destination on a mixed listener never advertises plain FTP", () => {
  const html = renderToStaticMarkup(<FtpsTransportNotice connection={{ transport: "tls-required", tlsAvailable: true, plainFtpAvailable: false, available: true }} />);
  expect(html).toContain("requires TLS for login and file data");
  expect(html).toContain("Use AUTH TLS and PROT P.");
  expect(html).toContain("Unencrypted FTP is unavailable for this destination.");
});

test("a required destination without certificates explains the missing setup", () => {
  const html = renderToStaticMarkup(<FtpsTransportNotice connection={{ transport: "tls-required", tlsAvailable: false, plainFtpAvailable: false, available: false }} />);
  expect(html).toContain('role="alert"');
  expect(html).toContain("The operator must configure TLS");
});
