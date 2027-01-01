import { describe, expect, it } from "vitest";
import { catalogOptions } from "./useLiveModelCatalog";
import { effortPickerStops } from "@/lib/grokCatalog";

describe("live CLI model capabilities", () => {
  const prior = [{ id: "default", label: "Old", contextWindow: 500000, reasoningEfforts: [{id:"high"}] }];
  const result = {
    defaultModelId: "default",
    models: [{ id: "default", label: "Auto", source: "official" }],
  };
  it("replaces previous-account capabilities without mixing profiles", () => {
    const [model] = catalogOptions({ ...result, origin: "unified-acp" }, prior);
    expect(model.supportsEffort).toBe(false);
    expect(model.reasoningEfforts).toBeUndefined();
    expect(model.contextWindow).toBeNull();
  });
  it("does not resurrect a fully hidden catalog", () => {
    expect(catalogOptions({ ...result, models: [] }, prior)).toEqual([]);
  });
  it("only offers speed for an explicit live official capability", () => {
    const supported = { id: "grok-4.7", label: "Grok", source: "official", supportsFast: true };
    const models = [
      supported,
      { ...supported, id: "default" },
      { ...supported, source: "custom" },
      { ...supported, supportsFast: undefined },
    ];
    const options = catalogOptions({ ...result, models, origin: "unified-acp" });
    expect(options.map((m) => m.supportsFast)).toEqual([true, false, false, false]);
    expect(catalogOptions({ ...result, models }, options)[0].supportsFast).toBe(false);
  });
  it("retains the live 1.x window on an incomplete disk refresh", () => {
    expect(catalogOptions(result, prior)[0].contextWindow).toBe(500000);
  });
  it("keeps every distinct 2.x effort selectable", () => {
    const ids = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
    expect(effortPickerStops(ids.map(id => ({ id }))).map(stop => stop.spawnId)).toEqual(ids);
  });
});
