import { describe, expect, test } from "bun:test";
import { accessNotDeployed, changesNotDeployed, releasedAt, sameAsDeployed } from "./deployed-changes";
import { sourceDigest } from "./source-digest";
import { createDefaultManifest, withVisibility } from "./manifest";

const actions = '{\n  "version": 1,\n  "actions": {}\n}';
const project = (files: Record<string, string> = {}, visibility: "public" | "private" = "public") => ({
  id: "app_1",
  files: { "actions.json": actions, "index.html": "<p>one</p>",...files }, manifest: withVisibility(createDefaultManifest(), visibility) });
const live = { manifest: withVisibility(createDefaultManifest(), "public"), actions, sourceDigest: await sourceDigest(project()) };

describe("changes not deployed", () => {
  test("reads the release time, or the first publish from an older Kernel", () => {
    expect(releasedAt({ createdAt: 1, releasedAt: 5 })).toBe(5);
    expect(releasedAt({ createdAt: 1 })).toBe(1);
  });

  test("a draft has nothing to deploy against", () => {
    expect(changesNotDeployed(project(), null, null)).toBe(false);
    expect(sameAsDeployed(project(), null, null)).toBeNull();
  });

  test("an actions.json that differs from the release's is a change, as Export says", async () => {
    const changed = project({ "actions.json": actions.replace("{}", '{"a":{}}') });
    expect(accessNotDeployed(project(), live)).toBe(false);
    expect(accessNotDeployed(changed, live)).toBe(true);
    expect(changesNotDeployed(changed, live, await sourceDigest(changed))).toBe(true);
  });

  test("a missing actions.json matches an empty action program", () => {
    const staticProject = project();
    delete staticProject.files["actions.json"];
    expect(accessNotDeployed(staticProject, live)).toBe(false);
  });

  test("who can open the app counts", () => {
    expect(accessNotDeployed(project({}, "private"), live)).toBe(true);
  });

  test("a new name waits for the next deploy", async () => {
    const digest = await sourceDigest(project());
    const published = { ...live, projectName: "Book club" };
    expect(sameAsDeployed({ ...project(), name: "Book club" }, published, digest)).toBe(true);
    expect(sameAsDeployed({ ...project(), name: "Reading club" }, published, digest)).toBe(false);
  });

  test("a card compares only known metadata until the files load", () => {
    const card = { ...project({}, "private"), files: {}, metadataOnly: {} };
    const published = { ...live, actions: '{"actions":{"list":{}}}' };
    expect(sameAsDeployed(card, published, null)).toBeNull();
    expect(sameAsDeployed({ ...card, metadataOnly: { visibility: "private" } }, published, null)).toBe(false);
    expect(sameAsDeployed({ ...card, metadataOnly: { sourceDigest: live.sourceDigest } }, published, null)).toBe(true);
    expect(sameAsDeployed({ ...card, metadataOnly: { sourceDigest: "changed" } }, published, null)).toBe(false);
  });

  test("other files compare against the digest the release names", async () => {
    expect(sameAsDeployed(project(), live, await sourceDigest(project()))).toBe(true);
    const edited = project({ "index.html": "<p>two</p>" });
    expect(changesNotDeployed(edited, live, await sourceDigest(edited))).toBe(true);
    expect(accessNotDeployed(edited, live)).toBe(false);
    expect(changesNotDeployed(project(), live, await sourceDigest({ files: { ...project().files } }))).toBe(false);
  });

  test("a release without a digest, or a digest not computed yet, says nothing", async () => {
    const edited = project({ "index.html": "<p>two</p>" });
    const { sourceDigest: _, ...old } = live;
    expect(sameAsDeployed(edited, old, await sourceDigest(edited))).toBeNull();
    expect(changesNotDeployed(edited, old, await sourceDigest(edited))).toBe(false);
    expect(sameAsDeployed(edited, live, null)).toBeNull();
  });
});
