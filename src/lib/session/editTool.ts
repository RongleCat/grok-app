// Match machine names, including namespaced MCP tools and camelCase aliases.
// Substring matching misclassified dispatch_agent, preview_patch, open_editor
// and clipboard_write_image as successful project edits.
function editToolName(kind: string | null | undefined): string {
  const name = kind?.trim().toLowerCase().split(/__|[.:/]/).pop();
  return name?.replace(/[_-]/g, "") ?? "";
}

const EDIT_TOOL_NAMES = new Set([
  "write", "writefile", "writetofile", "writetextfile", "filewrite", "overwrite",
  "fswritefile", "fswriteabsolute", "sshwritefile", "createfile", "deletefile",
  "edit", "editfile", "fileedit", "editconfigfile", "multiedit", "notebookedit", "editnotebook",
  "replace", "strreplace", "searchreplace", "searchandreplace", "replaceinfile",
  "replacestringinfile", "multireplacestringinfile", "replacefilecontent", "multireplacefilecontent",
  "patch", "patchfile", "applypatch", "applyfilepatch", "applydiff",
]);

export function isEditToolKind(kind: string | null | undefined): boolean {
  return EDIT_TOOL_NAMES.has(editToolName(kind));
}

/** Missing "before" alone cannot distinguish a new file from an overwrite. */
export function canPreviewCreatedFile(kind: string): boolean {
  return editToolName(kind) === "createfile";
}

export function editCompleted(status: string | undefined | null): boolean {
  return /^completed?$/i.test(status?.trim() ?? "");
}

type EditStep = {
  toolKind?: string | null;
  status?: string | null;
  isError?: boolean;
  streaming?: boolean;
};

export type EditIssue =
  | "chat.edit.failed"
  | "chat.edit.denied"
  | "chat.edit.cancelled"
  | "chat.edit.unconfirmed";

/** Only actual file tools can report a write outcome. Neither shell
 * commands nor assistant text establish whether a file was modified. */
export function editIssue(tool: EditStep, settled = false): EditIssue | undefined {
  if (!isEditToolKind(tool.toolKind)) return;
  const status = tool.status?.trim().toLowerCase();
  if (status === "denied" || status === "rejected") return "chat.edit.denied";
  if (status === "cancelled" || status === "canceled") return "chat.edit.cancelled";
  if (tool.isError || status === "failed" || status === "error") return "chat.edit.failed";
  if (editCompleted(status) && !tool.streaming) return;
  if (settled || (!tool.streaming && status === "unknown")) return "chat.edit.unconfirmed";
}
