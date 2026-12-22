import { describe, expect, test } from "bun:test";
import { shortcutFor } from "./shortcuts";

const chord = (key: string, inTextEntry = false) => ({ key, metaKey: true, ctrlKey: false, inTextEntry });

describe("editor shortcuts", () => {
  test("a chord needs a modifier", () => {
    expect(shortcutFor({ key: "1", metaKey: false, ctrlKey: false, inTextEntry: false })).toBeNull();
    expect(shortcutFor({ key: "1", metaKey: false, ctrlKey: true, inTextEntry: false })).toEqual({ kind: "show", panel: "code" });
  });

  test("the number keys open the four editor panels", () => {
    expect(shortcutFor(chord("1"))).toEqual({ kind: "show", panel: "code" });
    expect(shortcutFor(chord("2"))).toEqual({ kind: "show", panel: "data" });
    expect(shortcutFor(chord("3"))).toEqual({ kind: "show", panel: "files" });
    expect(shortcutFor(chord("4"))).toEqual({ kind: "show", panel: "settings" });
    expect(shortcutFor(chord("5"))).toBeNull();
    expect(shortcutFor(chord("0"))).toBeNull();
  });

  test("letter chords select File list, Describe and Preview", () => {
    expect(shortcutFor(chord("b"))).toEqual({ kind: "toggle-explorer" });
    expect(shortcutFor(chord("J"))).toEqual({ kind: "describe" });
    expect(shortcutFor(chord("U"))).toEqual({ kind: "show", panel: "preview" });
    expect(shortcutFor(chord("k"))).toBeNull();
    expect(shortcutFor(chord("constructor"))).toBeNull();
  });

  test("Return belongs to the surface being typed in", () => {
    expect(shortcutFor(chord("Enter"))).toEqual({ kind: "run" });
    expect(shortcutFor(chord("Enter", true))).toBeNull();
    expect(shortcutFor(chord("2", true))).toEqual({ kind: "show", panel: "data" });
  });
});
