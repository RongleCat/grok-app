/**
 * @vitest-environment jsdom
 *
 * Portal contract for composer-row chip menus (dialogs.md hard rules):
 * every chip pop must portal directly into document.body (never clipped by
 * overflow parents), carry the glass-listed `cmm__pop cmm__pop--portal`
 * material classes plus its chip-specific class, sit on the floating-menu
 * z-index layer, keep trigger aria wiring, and close on Escape / outside
 * mousedown while clicks inside the panel keep working.
 *
 * Written against the per-file portal copies first; now guards the shared
 * ComposerPortalPop layer so a refactor cannot silently drop the material
 * class (transparent panel) or the body portal (clipped menu).
 */
import { afterEach, describe, expect, it, vi } from "vitest";
import "@/test/jsdomStubs";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import {
  ComposerModelMenu,
  placeHubFlyout,
} from "@/components/ComposerModelMenu";
import { ComposerProjectMenu } from "@/components/ComposerProjectMenu";
import { ComposerWorktreeMenu } from "@/components/ComposerWorktreeMenu";
import { ContextUsageChip } from "@/components/ContextUsageChip";
import { parseContextInfoPayload } from "@/lib/contextInfoSnapshot";
import { FLOATING_MENU_Z_INDEX } from "@/lib/floatingMenu";
import type { ContextUsageDisplay } from "@/lib/contextUsage";

afterEach(cleanup);

/** The chip pop must be a direct child of body — that is the portal contract. */
function bodyPop(): HTMLElement | null {
  return document.body.querySelector<HTMLElement>(":scope > .cmm__pop");
}

function renderProjectMenu() {
  const onSelect = vi.fn();
  render(
    <ComposerProjectMenu
      activeProject={null}
      projects={[
        {
          id: "p1",
          name: "grok-app",
          path: "/code/grok-app",
          trusted: true,
          pathOk: true,
        },
      ]}
      labels={{
        noProject: "Default workspace",
        pickProject: "Project folder",
        addProject: "Add project",
      }}
      variant="context"
      onSelect={onSelect}
      onAdd={vi.fn()}
    />,
  );
  return { onSelect };
}

describe("composer chip portal pops", () => {
  it("project chip portals a material cmm pop into document.body", async () => {
    const user = userEvent.setup();
    renderProjectMenu();
    expect(bodyPop()).toBeNull();

    const trigger = screen.getByRole("button", { name: "Default workspace" });
    expect(trigger.getAttribute("aria-haspopup")).toBe("menu");
    await user.click(trigger);

    const pop = bodyPop();
    expect(pop).not.toBeNull();
    expect(pop!.parentElement).toBe(document.body);
    expect(pop!.className).toBe("cmm__pop cmm__pop--portal cpm__pop");
    expect(pop!.getAttribute("role")).toBe("menu");
    expect(pop!.getAttribute("aria-label")).toBe("Project folder");
    expect(pop!.style.position).toBe("fixed");
    expect(pop!.style.zIndex).toBe(String(FLOATING_MENU_Z_INDEX));
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
  });

  it("project chip closes on Escape and returns aria-expanded=false", async () => {
    const user = userEvent.setup();
    renderProjectMenu();
    const trigger = screen.getByRole("button", { name: "Default workspace" });
    await user.click(trigger);
    expect(bodyPop()).not.toBeNull();

    await user.keyboard("{Escape}");
    expect(bodyPop()).toBeNull();
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
  });

  it("project chip closes on outside mousedown but not on inside clicks", async () => {
    const user = userEvent.setup();
    const { onSelect } = renderProjectMenu();
    const trigger = screen.getByRole("button", { name: "Default workspace" });

    await user.click(trigger);
    fireEvent.mouseDown(document.body);
    expect(bodyPop()).toBeNull();

    await user.click(trigger);
    const row = screen.getByRole("menuitem", { name: "grok-app" });
    await user.click(row);
    expect(onSelect).toHaveBeenCalledWith(
      expect.objectContaining({ id: "p1" }),
    );
    expect(bodyPop()).toBeNull();
  });

  it("worktree chip portals its cwm pop with menu semantics", async () => {
    const user = userEvent.setup();
    render(
      <ComposerWorktreeMenu
        activePath="/code/grok-app"
        worktrees={[
          {
            path: "/code/grok-app",
            branch: "main",
            head: "abc123",
            isMain: true,
            detached: false,
            locked: false,
            prunable: false,
          },
        ]}
        worktreesAvailable={true}
        variant="context"
        labels={{
          worktrees: "Git worktrees",
          worktreesEmpty: "No linked worktrees",
          worktreesUnavailable: "Worktrees unavailable",
          worktreeCurrent: "current",
          worktreeMain: "main",
          worktreeDetached: "detached",
          worktreeTip: "Switch git worktree",
          worktreeNew: "New worktree",
          worktreeNewChat: "New worktree & chat",
          worktreeGc: "Clean stale worktrees",
        }}
        onSwitch={vi.fn()}
        onCreate={vi.fn()}
        onCreateAndChat={vi.fn()}
        onGc={vi.fn()}
      />,
    );

    await user.click(
      screen.getByRole("button", { name: "Switch git worktree" }),
    );
    const pop = bodyPop();
    expect(pop).not.toBeNull();
    expect(pop!.parentElement).toBe(document.body);
    expect(pop!.className).toBe("cmm__pop cmm__pop--portal cwm__pop");
    expect(pop!.getAttribute("role")).toBe("menu");
    expect(pop!.getAttribute("aria-label")).toBe("Git worktrees");
  });

  it("worktree chip lists branches and switches in place", async () => {
    const user = userEvent.setup();
    const onSwitchBranch = vi.fn();
    render(
      <ComposerWorktreeMenu
        activePath="/code/grok-app"
        worktrees={[
          {
            path: "/code/grok-app",
            branch: "main",
            head: "abc123",
            isMain: true,
            detached: false,
            locked: false,
            prunable: false,
          },
        ]}
        worktreesAvailable={true}
        branches={[
          { name: "main", current: true, remote: false },
          { name: "feat/login", current: false, remote: false },
          { name: "origin/only-remote", current: false, remote: true },
        ]}
        branchesAvailable={true}
        variant="context"
        labels={{
          worktrees: "Git worktrees",
          worktreesEmpty: "No linked worktrees",
          worktreesUnavailable: "Worktrees unavailable",
          worktreeCurrent: "current",
          worktreeMain: "main",
          worktreeDetached: "detached",
          worktreeTip: "Switch git worktree / branch",
          worktreeNew: "New worktree",
          worktreeNewChat: "New worktree & chat",
          worktreeGc: "Clean stale worktrees",
          branches: "Branches",
          branchesEmpty: "No branches",
          branchesSearchPlaceholder: "Filter branches…",
          branchRemote: "remote",
        }}
        onSwitch={vi.fn()}
        onSwitchBranch={onSwitchBranch}
        onCreate={vi.fn()}
        onCreateAndChat={vi.fn()}
        onGc={vi.fn()}
      />,
    );

    await user.click(
      screen.getByRole("button", { name: "Switch git worktree / branch" }),
    );
    expect(screen.getByText("Branches")).toBeTruthy();
    expect(screen.getByText("feat/login")).toBeTruthy();
    expect(screen.getByText("origin/only-remote")).toBeTruthy();
    await user.click(screen.getByRole("menuitem", { name: /feat\/login/ }));
    expect(onSwitchBranch).toHaveBeenCalledWith(
      expect.objectContaining({ name: "feat/login", remote: false }),
    );
  });

  it("context usage chip portals its ctx pop on the same layer", async () => {
    const user = userEvent.setup();
    const display: ContextUsageDisplay = {
      tokens: 12000,
      source: "known",
      label: "12k",
      lastCompact: null,
      breakdown: null,
      knownUsage: null,
      windowSize: 100000,
      percent: 12,
      cacheHitRate: null,
      cachedReadTokens: null,
    };
    render(
      <ContextUsageChip
        display={display}
        labels={{
          aria: "Context",
          tipUnknown: "unknown",
          tipEstimated: "estimated",
          tipKnown: "known",
          menuTitle: "Context usage",
          current: "Current",
          sourceKnown: "known",
          sourceEstimated: "estimated",
          sourceUnknown: "unknown",
          lastCompact: "Last compact",
          lastCompactNone: "never",
          tokensRange: "{before} → {after}",
          compactAction: "Compact now",
          heuristicNote: "heuristic",
          auto: "auto",
          manual: "manual",
          breakdownUser: "User",
          breakdownAssistant: "Assistant",
          breakdownThought: "Thought",
          breakdownEstimatedNote: "estimated rows",
          window: "Window",
          percentUsed: "Used",
          cacheHit: "Cache hit",
          systemPrompt: "System prompt",
          messages: "Messages",
          overhead: "Reasoning/overhead",
          free: "Free",
          alreadyCounted: "Already counted above",
          toolDefinitions: "Tool definitions",
          toolsDetail: "{count} tools",
          autoCompact: "Auto-compact at {percent}% · ~{remaining} tokens remaining",
          autoCompactNow: "Auto-compact triggers next turn (at {percent}%)",
          stats: "Turns: {turns} · Tool calls: {calls} · Compactions: {compactions}",
          summary: "{used} / {total} tokens ({percent})",
        }}
        onCompact={vi.fn()}
        locale="en"
      />,
    );

    await user.click(screen.getByRole("button", { name: "Context: 12k" }));
    const pop = bodyPop();
    expect(pop).not.toBeNull();
    expect(pop!.parentElement).toBe(document.body);
    expect(pop!.className).toBe("cmm__pop cmm__pop--portal ctx-chip__pop");
    expect(pop!.getAttribute("role")).toBe("menu");
    expect(pop!.getAttribute("aria-label")).toBe("Context usage");
    expect(pop!.style.zIndex).toBe(String(FLOATING_MENU_Z_INDEX));
  });

  it("shows the pager /context breakdown and hides the role estimate", async () => {
    const view = parseContextInfoPayload({
      result: {
        model: "grok-4.7",
        context: {
          used: 3300,
          total: 500000,
          systemPromptTokens: 1400,
          messageTokens: 2000,
          usagePct: 1,
          autoCompactThresholdPercent: 80,
          toolDefinitionsCount: 25,
          toolDefinitionsTokens: 9300,
          turnCount: 0,
          toolCallCount: 0,
          compactionCount: 0,
          usageCategories: [{ label: "Skills", tokens: 4800, detail: "53 skills" }],
        },
      },
    });
    expect(view).not.toBeNull();
    const display: ContextUsageDisplay = {
      tokens: 3300,
      source: "known",
      label: "3.3K",
      lastCompact: {
        trigger: "manual",
        tokensBefore: 208000,
        tokensAfter: 17000,
        messageId: "m1",
      },
      breakdown: {
        userTokens: 46,
        assistantTokens: 1000,
        thoughtTokens: 23000,
        systemTokens: null,
        toolsTokens: null,
        historyTokens: null,
        totalTokens: 24046,
        estimated: true,
      },
      knownUsage: null,
      windowSize: 500000,
      percent: 0.66,
      cacheHitRate: null,
      cachedReadTokens: null,
      contextInfo: view,
      contextInfoNonce: 1,
    };
    render(
      <ContextUsageChip
        display={display}
        labels={{
          aria: "Context",
          tipUnknown: "unknown",
          tipEstimated: "estimated",
          tipKnown: "known",
          menuTitle: "Context usage",
          current: "Current",
          sourceKnown: "known",
          sourceEstimated: "estimated",
          sourceUnknown: "unknown",
          lastCompact: "Last compact",
          lastCompactNone: "never",
          tokensRange: "{before} → {after}",
          compactAction: "Compact now",
          heuristicNote: "Usage reported by the CLI each turn. Role split is an estimate.",
          auto: "auto",
          manual: "manual",
          breakdownUser: "User messages",
          breakdownAssistant: "Assistant messages",
          breakdownThought: "Thought / reasoning",
          breakdownEstimatedNote: "Role split is estimated only. Free capacity unknown.",
          window: "Window",
          percentUsed: "Used",
          cacheHit: "Cache hit",
          systemPrompt: "System prompt",
          messages: "Messages",
          overhead: "Reasoning/overhead",
          free: "Free",
          alreadyCounted: "Already counted above",
          toolDefinitions: "Tool definitions",
          toolsDetail: "{count} tools",
          autoCompact: "Auto-compact at {percent}% · ~{remaining} tokens remaining",
          autoCompactNow: "Auto-compact triggers next turn (at {percent}%)",
          stats: "Turns: {turns} · Tool calls: {calls} · Compactions: {compactions}",
          summary: "{used} / {total} tokens ({percent})",
        }}
        onCompact={vi.fn()}
        locale="en"
      />,
    );

    await waitFor(() => expect(bodyPop()).not.toBeNull());
    const pop = bodyPop()!;
    expect(pop.className).toContain("ctx-chip__pop--snapshot");
    expect(pop.textContent).toContain("3.3K / 500K tokens (0.66%)");
    expect(pop.textContent).toContain("grok-4.7");
    expect(pop.textContent).toContain("System prompt");
    expect(pop.textContent).toContain("1.9K");
    expect(pop.textContent).toContain("Already counted above");
    expect(pop.textContent).toContain("25 tools");
    expect(pop.textContent).toContain("53 skills");
    expect(pop.textContent).toContain("Auto-compact at 80%");
    expect(pop.textContent).toContain("Turns: 0 · Tool calls: 0 · Compactions: 0");
    expect(pop.querySelectorAll(".ctx-bar__row")).toHaveLength(5);
    expect(pop.querySelectorAll(".ctx-bar__c")).toHaveLength(100);
    expect(pop.textContent).not.toContain("User messages");
    expect(pop.textContent).not.toContain("Role split is estimated");
    expect(pop.textContent).not.toContain("Last compact");
  });

  it("model chip keeps dialog semantics and aria-controls wiring", async () => {
    const user = userEvent.setup();
    render(
      <ComposerModelMenu
        modelId="test-model"
        effort="high"
        labels={{
          model: "Model",
          effort: "Effort",
          effortHigh: "High",
          effortMedium: "Medium",
          effortLow: "Low",
          modelSearchPlaceholder: "Search models",
          modelSearchEmpty: "No models",
          modelGroupOfficial: "Official",
          contextWindow: "Context window",
          contextWindowOfficial: "official",
          contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens",
          contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown",
        }}
        onEffort={vi.fn()}
      />,
    );

    const trigger = screen.getByRole("button", { name: "Model" });
    expect(trigger.getAttribute("aria-haspopup")).toBe("dialog");
    await user.click(trigger);

    const pop = bodyPop();
    expect(pop).not.toBeNull();
    expect(pop!.parentElement).toBe(document.body);
    expect(pop!.classList.contains("cmm__pop")).toBe(true);
    expect(pop!.classList.contains("cmm__pop--portal")).toBe(true);
    expect(pop!.classList.contains("cmm__pop--model")).toBe(true);
    expect(pop!.getAttribute("role")).toBe("dialog");
    expect(pop!.getAttribute("aria-label")).toBe("Model");
    expect(pop!.id).not.toBe("");
    expect(trigger.getAttribute("aria-controls")).toBe(pop!.id);
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
  });

  it("hides unsupported effort controls for Auto without hiding other choices", async () => {
    const user = userEvent.setup();
    const onModel = vi.fn();
    render(
      <ComposerModelMenu
        modelId="default"
        models={[{id:"default",label:"Auto",supportsEffort:false},{id:"other",label:"Other"}]}
        effort="high"
        labels={{
          model: "Model", effort: "Effort", effortHigh: "High", effortMedium: "Medium",
          effortLow: "Low", modelSearchPlaceholder: "Search models", modelSearchEmpty: "No models",
          modelGroupOfficial: "Official", contextWindow: "Context window",
          contextWindowOfficial: "official", contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens", contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown", advanced: "Advanced",
        }}
        onModel={onModel}
        onEffort={vi.fn()}
      />,
    );
    const trigger = screen.getByRole("button", { name: "Model" });
    await user.click(trigger);
    expect(trigger.textContent).not.toContain("High");
    expect(screen.queryByRole("slider")).toBeNull();
    await user.click(screen.getByRole("button", { name: "Other" }));
    expect(onModel).toHaveBeenCalledWith("other");
  });

  async function openModelSearch() {
    const user = userEvent.setup();
    const onModel = vi.fn();
    render(
      <ComposerModelMenu
        modelId="grok-4.7"
        effort="high"
        labels={{
          model: "Model", effort: "Effort", effortHigh: "High", effortMedium: "Medium",
          effortLow: "Low", modelSearchPlaceholder: "Search models", modelSearchEmpty: "No models",
          modelGroupOfficial: "Official", contextWindow: "Context window",
          contextWindowOfficial: "official", contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens", contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown", advanced: "Advanced",
        }}
        onModel={onModel}
        onEffort={vi.fn()}
      />,
    );
    const trigger = screen.getByRole("button", { name: "Model" });
    await user.click(trigger);
    const search = screen.getByRole("searchbox");
    return { user, onModel, trigger, search };
  }

  it("returns focus on Escape and supports immediately reopening with Enter", async () => {
    const { user, onModel, trigger, search } = await openModelSearch();
    await user.type(search, "4.6{ArrowDown}");
    expect(document.activeElement).toBe(screen.getByRole("button", { name: /Grok 4\.6/ }));
    await user.keyboard("{Escape}");
    expect(document.activeElement).toBe(trigger);
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    await user.keyboard("{Enter}");
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("searchbox")));
    expect(screen.getByRole<HTMLInputElement>("searchbox").value).toBe("");
    expect(onModel).not.toHaveBeenCalled();
  });

  it("keeps IME candidate confirmation and cancellation inside model search", async () => {
    const { onModel, trigger, search } = await openModelSearch();
    fireEvent.keyDown(search, {key: "Enter", keyCode: 229});
    expect(onModel).not.toHaveBeenCalled();
    fireEvent.keyDown(search, {key: "Escape", isComposing: true});
    fireEvent.keyDown(search, {key: "Escape", keyCode: 229});
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
    expect(document.activeElement).toBe(search);
  });

  it("filters and switches models from the first screen with the keyboard", async () => {
    const { user, onModel, trigger, search } = await openModelSearch();
    expect(screen.getByRole("button", { name: "Grok 4.7" }).getAttribute("aria-pressed")).toBe("true");
    await user.type(search, "missing{Enter}");
    expect(screen.getByRole("status").textContent).toBe("No models");
    expect(onModel).not.toHaveBeenCalled();
    await user.clear(search);
    await user.type(search, "4.6{ArrowDown}{Enter}");
    expect(onModel).toHaveBeenCalledExactlyOnceWith("grok-4.6");
    expect(document.activeElement).toBe(trigger);
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
  });

  it("distinguishes same-name models and keeps the source visible after filtering to a single ID", async () => {
    const user = userEvent.setup();
    const onModelPick = vi.fn();
    const menu = (providerId?: string) => (
      <ComposerModelMenu
        modelId={providerId ? "custom-id" : "official-id"}
        activeSource={providerId ? "custom" : "official"}
        activeProviderId={providerId}
        models={[
          { id: "official-id", label: "Coder" },
          { id: "another-id", label: "Other" },
        ]}
        providers={["east", "west"].map((id) => ({
          id, name: "Relay", model: "custom-id",
          models: [
            { id: "custom-id", name: "Coder" },
            ...(id === "west" ? [{ id: "extra-id", name: "Research" }] : []),
          ],
        }))}
        effort="high"
        labels={{
          model: "Model", effort: "Effort", effortHigh: "High", effortMedium: "Medium",
          effortLow: "Low", modelSearchPlaceholder: "Search models", modelSearchEmpty: "No models",
          modelGroupOfficial: "Official", contextWindow: "Context window",
          contextWindowOfficial: "official", contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens", contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown", advanced: "Advanced",
        }}
        onModelPick={onModelPick}
        onEffort={vi.fn()}
      />
    );
    const { rerender } = render(menu());
    const trigger = screen.getByRole("button", { name: "Model" });
    await user.click(trigger);
    expect(screen.getByText("official-id")).toBeTruthy();
    expect(screen.getAllByText("custom-id")).toHaveLength(2);
    expect(screen.getByRole("button", { name: /Coder.*official-id.*Official/ }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByRole("button", { name: /Coder.*Relay.*east/ })).toBeTruthy();
    expect(screen.getByRole("button", { name: /Coder.*Relay.*west/ })).toBeTruthy();
    expect(screen.queryByText("another-id")).toBeNull();
    const search = screen.getByRole("searchbox");
    await user.type(search, "another-id");
    expect(screen.getByText("Official")).toBeTruthy();
    expect(screen.getByText("another-id")).toBeTruthy();
    await user.clear(search);
    await user.type(search, "Research");
    expect(screen.getByText("Relay · west")).toBeTruthy();
    expect(screen.getByText("extra-id")).toBeTruthy();
    await user.clear(search);
    await user.type(search, "west");
    expect(screen.getByText("Relay · west")).toBeTruthy();
    expect(screen.getByText("custom-id")).toBeTruthy();
    await user.keyboard("{ArrowDown}{Enter}");
    expect(onModelPick).toHaveBeenCalledExactlyOnceWith({
      kind: "custom", providerId: "west", modelId: "custom-id",
    });
    rerender(menu("west"));
    await waitFor(() => expect(bodyPop()).toBeNull());
    await user.click(trigger);
    const active = screen.getByRole("button", { name: /Coder.*Relay.*west/ });
    expect(active.getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByRole("button", { name: /Coder.*Relay.*east/ }).getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByRole("button", { name: /Coder.*Official/ }).getAttribute("aria-pressed")).toBe("false");
  });

  it("opens a combined model menu with an effort slider and Advanced", async () => {
    const user = userEvent.setup();
    render(
      <ComposerModelMenu
        modelId="test-model"
        effort="high"
        labels={{
          model: "Model",
          effort: "Effort",
          effortHigh: "High",
          effortMedium: "Medium",
          effortLow: "Low",
          modelSearchPlaceholder: "Search models",
          modelSearchEmpty: "No models",
          modelGroupOfficial: "Official",
          contextWindow: "Context window",
          contextWindowOfficial: "official",
          contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens",
          contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown",
          advanced: "Advanced",
        }}
        onEffort={vi.fn()}
      />,
    );

    expect(screen.queryByRole("button", { name: "Effort" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Model" }));
    const pop = bodyPop();
    expect(pop).not.toBeNull();
    expect(pop!.querySelector('[role="slider"]')).not.toBeNull();
    expect(pop!.textContent ?? "").toMatch(/Effort High/);
    expect(screen.getByRole("button", { name: "Advanced" })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Advanced" }));
    expect(screen.queryByRole("searchbox", { name: "Search models" })).toBeNull();
    expect(pop!.textContent ?? "").toMatch(/Model/);
    expect(pop!.textContent ?? "").toMatch(/Effort/);
    expect(pop!.classList.contains("cmm__pop--hub")).toBe(true);
    const hubModel = pop!.querySelector(".cmm__row");
    expect(hubModel).not.toBeNull();
    fireEvent.mouseEnter(hubModel!);
    const flyout = await waitFor(() => {
      const el = document.body.querySelector<HTMLElement>(
        ":scope > .cmm__pop--flyout",
      );
      expect(el).not.toBeNull();
      return el!;
    });
    expect(flyout.parentElement).toBe(document.body);
    expect(flyout.style.zIndex).toBe(pop!.style.zIndex);
    expect(flyout.classList.contains("cmm__pop--flyout-models")).toBe(true);
    expect(
      screen.getByRole("searchbox", { name: "Search models" }),
    ).toBeTruthy();
  });

  it("keeps Advanced hub and model flyout open after picking a model", async () => {
    const user = userEvent.setup();
    const onModel = vi.fn();
    render(
      <ComposerModelMenu
        modelId="grok-4.6"
        effort="high"
        labels={{
          model: "Model",
          effort: "Effort",
          effortHigh: "High",
          effortMedium: "Medium",
          effortLow: "Low",
          modelSearchPlaceholder: "Search models",
          modelSearchEmpty: "No models",
          modelGroupOfficial: "Official",
          contextWindow: "Context window",
          contextWindowOfficial: "official",
          contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens",
          contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown",
          advanced: "Advanced",
        }}
        onModel={onModel}
        onEffort={vi.fn()}
      />,
    );

    await user.click(screen.getByRole("button", { name: "Model" }));
    await user.click(screen.getByRole("button", { name: "Advanced" }));
    const pop = bodyPop();
    expect(pop).not.toBeNull();
    fireEvent.mouseEnter(pop!.querySelector(".cmm__row")!);
    const pick = await waitFor(() => {
      const el = screen.getByRole("button", { name: /Grok 4\.5/ });
      expect(el).toBeTruthy();
      return el;
    });
    await user.click(pick);
    expect(onModel).toHaveBeenCalledWith("grok-4.5");
    expect(bodyPop()).not.toBeNull();
    expect(bodyPop()!.classList.contains("cmm__pop--hub")).toBe(true);
    expect(
      document.body.querySelector(":scope > .cmm__pop--flyout"),
    ).not.toBeNull();
    expect(screen.getByRole("button", { name: "Advanced" })).toBeTruthy();
    expect(
      screen.getByRole("searchbox", { name: "Search models" }),
    ).toBeTruthy();
    const hubModel = pop!.querySelector(".cmm__row");
    await user.keyboard("{Escape}");
    expect(document.activeElement).toBe(hubModel);
    expect(hubModel!.getAttribute("aria-expanded")).toBe("false");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(document.activeElement).toBe(screen.getByRole("searchbox")));
    await user.keyboard("{Escape}");
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Model" }));
  });

  it("pins a left flyout to the hub inner edge on the same z layer", () => {
    const hub = {
      left: 720,
      right: 1000,
      top: 200,
      bottom: 360,
      width: 280,
      height: 160,
      x: 720,
      y: 200,
      toJSON() {
        return this;
      },
    } as DOMRect;
    const prev = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 1024 });
    Object.defineProperty(window, "innerHeight", { configurable: true, value: 800 });
    const { pos, side } = placeHubFlyout(hub, null, "effort");
    expect(side).toBe("left");
    expect(pos.zIndex).toBe(FLOATING_MENU_Z_INDEX);
    expect(pos.left).toBe("auto");
    expect(pos.right).toBe(1024 - 720 + 8);
    expect(pos.top).toBe(200);
    expect(pos.maxHeight).toBeLessThanOrEqual(280);
    const rightHub = { ...hub, left: 80, right: 360, x: 80 } as DOMRect;
    const right = placeHubFlyout(rightHub, null, "models");
    expect(right.side).toBe("right");
    expect(right.pos.left).toBe(360 + 8);
    expect(right.pos.maxHeight).toBe(240);
    const windowRow = {
      ...hub,
      top: 292,
      bottom: 324,
      y: 292,
      height: 32,
    } as DOMRect;
    const windowFly = placeHubFlyout(hub, null, "window", windowRow);
    expect(windowFly.side).toBe("left");
    expect(windowFly.pos.top).toBe(292);
    expect(windowFly.pos.right).toBe(1024 - 720 + 8);
    expect(windowFly.pos.width).toBe(260);
    expect(windowFly.pos.maxWidth).toBe(260);
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 800 });
    const tight = {
      ...hub,
      left: 420,
      right: 700,
      x: 420,
      width: 280,
    } as DOMRect;
    const flipped = placeHubFlyout(tight, null, "models");
    expect(flipped.side).toBe("left");
    expect(flipped.pos.left).toBe("auto");
    const flippedRight = Number(flipped.pos.right);
    const flippedW = Number(flipped.pos.width);
    expect(800 - flippedRight).toBeLessThanOrEqual(800 - 8);
    expect(800 - flippedRight - flippedW).toBeGreaterThanOrEqual(8);
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 400 });
    const squeezedHub = {
      ...hub,
      left: 40,
      right: 320,
      x: 40,
      width: 280,
    } as DOMRect;
    const clamped = placeHubFlyout(squeezedHub, null, "models");
    const cLeft = Number(clamped.pos.left === "auto" ? 8 : clamped.pos.left);
    const cW = Number(clamped.pos.width);
    if (clamped.pos.left === "auto") {
      const rightEdge = 400 - Number(clamped.pos.right);
      expect(rightEdge - cW).toBeGreaterThanOrEqual(8);
      expect(rightEdge).toBeLessThanOrEqual(400 - 8);
    } else {
      expect(cLeft).toBeGreaterThanOrEqual(8);
      expect(cLeft + cW).toBeLessThanOrEqual(400 - 8);
    }
    Object.defineProperty(window, "innerWidth", { configurable: true, value: prev });
  });

  it("reopens the effort slider after closing from Advanced", async () => {
    const user = userEvent.setup();
    render(
      <ComposerModelMenu
        modelId="test-model"
        effort="high"
        labels={{
          model: "Model",
          effort: "Effort",
          effortHigh: "High",
          effortMedium: "Medium",
          effortLow: "Low",
          modelSearchPlaceholder: "Search models",
          modelSearchEmpty: "No models",
          modelGroupOfficial: "Official",
          contextWindow: "Context window",
          contextWindowOfficial: "official",
          contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens",
          contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown",
          advanced: "Advanced",
        }}
        onEffort={vi.fn()}
      />,
    );

    const trigger = screen.getByRole("button", { name: "Model" });
    await user.click(trigger);
    await user.click(screen.getByRole("button", { name: "Advanced" }));
    expect(screen.queryByRole("searchbox", { name: "Search models" })).toBeNull();
    fireEvent.mouseDown(document.body);
    await waitFor(() => expect(bodyPop()).toBeNull(), { timeout: 1000 });
    await user.click(trigger);
    const pop = bodyPop();
    expect(pop).not.toBeNull();
    expect(pop!.querySelector('[role="slider"]')).not.toBeNull();
    expect(screen.getByRole("searchbox", { name: "Search models" })).toBeTruthy();
  });

  it("keeps context-window Save reachable in the Advanced flyout", async () => {
    const user = userEvent.setup();
    const onContextWindow = vi.fn();
    render(
      <ComposerModelMenu
        modelId="test-model"
        effort="high"
        contextWindow={500000}
        contextWindowEditable
        onContextWindow={onContextWindow}
        labels={{
          model: "Model",
          effort: "Effort",
          effortHigh: "High",
          effortMedium: "Medium",
          effortLow: "Low",
          modelSearchPlaceholder: "Search models",
          modelSearchEmpty: "No models",
          modelGroupOfficial: "Official",
          contextWindow: "Context window",
          contextWindowOfficial: "official",
          contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens",
          contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown",
          advanced: "Advanced",
        }}
        onEffort={vi.fn()}
      />,
    );

    await user.click(screen.getByRole("button", { name: "Model" }));
    await user.click(screen.getByRole("button", { name: "Advanced" }));
    const pop = bodyPop();
    expect(pop).not.toBeNull();
    const rows = pop!.querySelectorAll(".cmm__row");
    expect(rows.length).toBeGreaterThanOrEqual(3);
    fireEvent.mouseEnter(rows[2]!);
    const flyout = await waitFor(() => {
      const el = document.body.querySelector<HTMLElement>(
        ':scope > .cmm__pop--flyout[data-kind="window"]',
      );
      expect(el).not.toBeNull();
      return el!;
    });
    expect(flyout.querySelector(".cmm__window-edit")).not.toBeNull();
    expect(flyout.querySelector(".cmm__inline-edit")).not.toBeNull();
    const save = screen.getByRole("button", { name: "Save" });
    expect(save.classList.contains("cmm__inline-save")).toBe(true);
    expect((save as HTMLButtonElement).disabled).toBe(false);
    await user.click(save);
    expect(onContextWindow).toHaveBeenCalledWith(500000);
  });

  it("lists official context windows advertised by the model", async () => {
    const user = userEvent.setup();
    const onContextWindow = vi.fn();
    render(
      <ComposerModelMenu
        locale="en"
        modelId="grok-4.7"
        effort="high"
        contextWindow={256000}
        models={[
          {
            id: "grok-4.7",
            label: "Grok 4.7",
            contextWindow: 256000,
            contextWindows: [256000, 500000],
          },
        ]}
        onContextWindow={onContextWindow}
        labels={{
          model: "Model",
          effort: "Effort",
          effortHigh: "High",
          effortMedium: "Medium",
          effortLow: "Low",
          modelSearchPlaceholder: "Search models",
          modelSearchEmpty: "No models",
          modelGroupOfficial: "Official",
          contextWindow: "Context window",
          contextWindowOfficial: "official",
          contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens",
          contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown",
          advanced: "Advanced",
        }}
        onEffort={vi.fn()}
      />,
    );

    await user.click(screen.getByRole("button", { name: "Model" }));
    await user.click(screen.getByRole("button", { name: "Advanced" }));
    const pop = bodyPop();
    expect(pop).not.toBeNull();
    fireEvent.mouseEnter(pop!.querySelectorAll(".cmm__row")[2]!);
    const flyout = await waitFor(() => {
      const el = document.body.querySelector<HTMLElement>(
        ':scope > .cmm__pop--flyout[data-kind="window"]',
      );
      expect(el).not.toBeNull();
      return el!;
    });
    expect(flyout.querySelector(".cmm__window-edit")).toBeNull();
    expect(flyout.textContent ?? "").not.toMatch(/unknown/);
    await user.click(screen.getByRole("button", { name: "500K" }));
    expect(onContextWindow).toHaveBeenCalledWith(500000);
  });

  it("localizes grok-4.6 xhigh via effort i18n in composer menu", async () => {
    const user = userEvent.setup();
    render(
      <ComposerModelMenu
        modelId="grok-4.6"
        effort="xhigh"
        labels={{
          model: "Model",
          effort: "Effort",
          effortHigh: "High",
          effortMedium: "Medium",
          effortLow: "Low",
          effortXhigh: "Extra high",
          effortExtra: "Extra",
          modelSearchPlaceholder: "Search models",
          modelSearchEmpty: "No models",
          modelGroupOfficial: "Official",
          contextWindow: "Context window",
          contextWindowOfficial: "official",
          contextWindowCustom: "custom",
          contextWindowPlaceholder: "tokens",
          contextWindowSave: "Save",
          contextWindowOfficialHint: "unknown",
          advanced: "Advanced",
        }}
        onEffort={vi.fn()}
      />,
    );

    await user.click(screen.getByRole("button", { name: "Model" }));
    const pop = bodyPop();
    expect(pop).not.toBeNull();
    expect(pop!.textContent ?? "").toMatch(/Effort Extra high/);
    expect(pop!.textContent ?? "").not.toMatch(/\bxhigh\b/);
    await user.click(screen.getByRole("button", { name: "Advanced" }));
    expect(screen.queryByRole("searchbox", { name: "Search models" })).toBeNull();
    expect(pop!.textContent ?? "").toMatch(/Extra high/);
    expect(pop!.textContent ?? "").not.toMatch(/\bxhigh\b/);
  });
});
