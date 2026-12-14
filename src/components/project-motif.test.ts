import { expect, test } from "bun:test";
import { colors, motifs, motifNames, preference, saveMotif, suggestedMotif } from "./project-motif";

test("titles suggest the same motif across case, accents and punctuation", () => {
  expect(suggestedMotif("Mi CAFÉ")).toBe("Coffee");
  expect(suggestedMotif("Café-bar")).toBe("Coffee");
  expect(suggestedMotif("Flower garden")).toBe("Flower");
  expect(suggestedMotif("Biblioteca de Alba")).toBe("Book");
  expect(suggestedMotif("Órbita 5")).toBe(suggestedMotif("orbita 5"));
  for (const name of motifNames) {
    const rows = motifs[name][1].split(" ");
    expect(rows.length).toBeLessThanOrEqual(11);
    for (const row of rows) {
      expect(row.length).toBeLessThanOrEqual(11);
      for (const pixel of row) if (pixel !== ".") expect(colors[pixel]).toBeDefined();
    }
  }
});

test("a failed preference write keeps the suggested icon", () => {
  const store = { getItem: () => null, setItem() {}, removeItem() {} };
  expect(saveMotif(store, "project", "Radio")).toBe(false);
  expect(preference(store, "project")).toBeUndefined();
});
