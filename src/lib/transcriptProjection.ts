import { isTurnPromptMessage, weaveToolsIntoAssistantSegments, type ChatMessage } from "./session";
import { buildSessionMessageNodes } from "./sessionMessageNodes";

function project(rows: ChatMessage[]) {
  return {
    messageNodes: buildSessionMessageNodes(rows),
    wovenMessages: weaveToolsIntoAssistantSegments(rows),
  };
}

/**
 * One projection per mounted transcript. Retain just its settled prefix,
 * never past sessions or successive copies of the growing live turn.
 * All reducers replace changed rows. Check every reference, including tool
 * rows, so late approvals, journal repairs and rewinds invalidate the cache.
 */
export function createTranscriptProjection() {
  let prefix: ChatMessage[] = [];
  let history = project(prefix);
  let promptCount = 0;
  return (rows: ChatMessage[]) => {
    // Keep the whole active prompt, including mid-turn steers, together.
    // If an older turn is still streaming it must also be recomputed.
    let start = 0;
    for (let i = 0; i < rows.length; i++) {
      const row = rows[i]!;
      if (isTurnPromptMessage(row)) start = i;
      if (row.streaming) break;
    }
    if (prefix.length !== start || !prefix.every((row, i) => row === rows[i])) {
      prefix = rows.slice(0, start);
      history = project(prefix);
      promptCount = 0;
      for (const node of history.messageNodes) {
        if (node.promptIndex !== null) promptCount++;
      }
    }
    if (!start) return project(rows);

    const tail = project(rows.slice(start));
    // Rail positions refer to the raw journal. Weaving can fold multiple
    // assistant fragments into a single display row.
    for (const node of tail.messageNodes) {
      node.messageIndex += start;
      node.nodeIndex += history.messageNodes.length;
      if (node.promptIndex !== null) node.promptIndex += promptCount;
    }
    return {
      messageNodes: history.messageNodes.concat(tail.messageNodes),
      wovenMessages: history.wovenMessages.concat(tail.wovenMessages),
    };
  };
}
