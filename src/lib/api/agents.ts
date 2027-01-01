/** API domain: agents */

import type { WorkflowInvokePath, WorkflowRunMode, WorkflowRunReason } from "../workflows";
import {
  invoke,
} from "./host";

export type AgentCatalogEntry = {
  name: string;
  source: string;
  description?: string | null;
  path?: string | null;
};

export type AgentsCatalogResult = {
  agents: AgentCatalogEntry[];
};

export async function agentsCatalog(projectPath?: string | null) {
  return invoke<AgentsCatalogResult>("agents_catalog", {
    projectPath: projectPath ?? null,
  });
}

/** Agent definition row from host `agents_list` (filesystem discovery). */
export type AgentDefDto = {
  name: string;
  path: string;
  /** "project" | "user" | "bundled" */
  scope: string;
  description?: string | null;
};

export type PersonaDefDto = {
  name: string;
  path: string;
  scope: string;
};

export type AgentsListResult = {
  agents: AgentDefDto[];
  personas: PersonaDefDto[];
  userAgentsDir?: string;
  projectAgentsDir?: string | null;
  bundledAgentsDir?: string;
  userPersonasDir?: string;
  projectPersonasDir?: string | null;
  bundledPersonasDir?: string;
};

/** List agent + persona definition files (no CLI required). */
export async function agentsList(projectPath?: string | null) {
  return invoke<AgentsListResult>("agents_list", {
    projectPath: projectPath ?? null,
  });
}

/** Discovered workflow script row from host `workflows_list`. */
export type WorkflowDefDto = {
  name: string;
  path: string;
  scope: string;
};

export type WorkflowsListResult = {
  workflows: WorkflowDefDto[];
  /** False for a detected 0.x/1.x CLI. Otherwise use JavaScript. */
  javascript?: boolean;
  userDir?: string;
  projectDir?: string | null;
  agentHomeDir?: string | null;
  /** Bundled create-workflow skill path (may be missing on disk). */
  createWorkflowSkill?: string;
};

/**
 * Read-only discovery of Grok Build JavaScript and legacy Rhai workflows.
 */
export async function workflowsList(projectPath?: string | null) {
  return invoke<WorkflowsListResult>("workflows_list", {
    projectPath: projectPath ?? null,
  });
}

/** Local metadata check or legacy headless result from `workflows_run`. */
export type WorkflowRunResultDto = {
  ok: boolean;
  reason: WorkflowRunReason;
  workflowName: string;
  mode: string;
  log?: string | null;
  truncated?: boolean;
  durationMs?: number;
  cliPath?: string | null;
  cliVersion?: string | null;
  invokePath?: WorkflowInvokePath;
};

/**
 * Use metadata for local checks. JavaScript execution starts in the session
 * composer. Validate and launch retain the legacy headless protocol.
 */
export async function workflowsRun(opts: {
  name: string;
  projectPath?: string | null;
  mode?: WorkflowRunMode | string | null;
  timeoutMs?: number | null;
}) {
  return invoke<WorkflowRunResultDto>("workflows_run", {
    name: opts.name,
    projectPath: opts.projectPath ?? null,
    mode: opts.mode ?? "validate",
    timeoutMs: opts.timeoutMs ?? null,
  });
}

/** Result of host `workflows_create`. */
export type WorkflowsCreateResult = {
  name: string;
  path: string;
  scope: string;
  created: boolean;
  overwritten: boolean;
};

/**
 * The host rechecks the previewed destination before creating the template.
 */
export async function workflowsCreate(opts: {
  name: string;
  scope?: "user" | "project" | string;
  projectPath?: string | null;
  force?: boolean;
  expectedPath?: string | null;
}) {
  return invoke<WorkflowsCreateResult>("workflows_create", {
    name: opts.name,
    scope: opts.scope ?? "user",
    projectPath: opts.projectPath ?? null,
    force: opts.force ?? false,
    expectedPath: opts.expectedPath ?? null,
  });
}

export type AgentsScaffoldResult = {
  name: string;
  path: string;
  scope: string;
  created: boolean;
  overwritten: boolean;
};

/**
 * Create `{name}.md` under user GROK_HOME agents or project `.grok/agents`.
 * Rejects overwrite unless `force` is true.
 */
export async function agentsScaffold(opts: {
  name: string;
  scope?: "user" | "project" | string;
  projectPath?: string | null;
  force?: boolean;
  description?: string | null;
}) {
  return invoke<AgentsScaffoldResult>("agents_scaffold", {
    name: opts.name,
    scope: opts.scope ?? "user",
    projectPath: opts.projectPath ?? null,
    force: opts.force ?? false,
    description: opts.description ?? null,
  });
}

