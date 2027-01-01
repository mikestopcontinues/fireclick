// Native Pi Roam worker facet for FireClick (`fireclick.harness`).
// Routes every lifecycle hook (`beforeRequest`, `beforeTool`, `afterTool`, `beforeCompact`,
// `onRunEnd`) through `SessionHarness` + `MachineProcesses` onto the conversation's active
// `ExecutionEnv`, so both local and remote SSH sessions (containers, remote dev boxes, etc.)
// invoke the working machine's `fireclick` binary and project store directly.
import { type Context, contribute, defineFacet, withCancel } from "@earendil-works/pi-roam/v1";
import { conversationKey } from "@earendil-works/pi-roam/v1/harness";
import {
  type Api,
  CompactionTask,
  type ConversationId,
  clampThinkingLevel,
  defineExtension,
  type EntryId,
  type ExecutionEnv,
  GenerationTask,
  hook,
  type Model,
  type TaskId,
  ToolTask,
  WorkerRuntime,
} from "@earendil-works/pi-roam/v1/worker";
import { MachineProcesses } from "@earendil-works/pi-roam/v1/worker/environments";
import { HarnessPlugins, SessionHarness } from "@earendil-works/pi-roam/v1/worker/harness";
import { FireclickRoamBridge } from "./core.ts";
import { fireclickPlugin } from "./plugin.ts";

const TURN_BRIEF_MEMO = fireclickPlugin.id("turn-brief");

export default defineFacet((host) => {
  contribute(host, fireclickPlugin.id("hooks"), (part) => {
    const harnesses = part.registry(SessionHarness);
    const processes = part.registry(MachineProcesses);
    const sessionId = part.registry(WorkerRuntime).value.session;

    const bridge = new FireclickRoamBridge<
      Context,
      ConversationId,
      EntryId,
      TaskId,
      ExecutionEnv,
      Model<Api>
    >({
      sessionId,
      memoKey: TURN_BRIEF_MEMO,
      withCancel,
      clampThinkingLevel,
      resolveEnv: async (conversationId, context) => {
        const open = harnesses.value;
        if (open === undefined || open.closing) return undefined;
        const location = await open.location(conversationKey(conversationId), context);
        if (location === undefined) return undefined;
        return open.env(location, context);
      },
      getStarter: () => processes.value,
    });

    part.contribute(HarnessPlugins, [
      defineExtension({
        name: fireclickPlugin.id("hooks"),
        hooks: [
          hook(GenerationTask, {
            beforeRequest: async (request, api, context) => {
              try {
                return await bridge.beforeRequest(request, api, context);
              } catch {
                return undefined;
              }
            },
            onRunEnd: async (end, api, context) => {
              try {
                await bridge.onRunEnd(end, api, context);
              } catch {
                // Observe-only hook: never surface internal bridge errors to Durable.
              }
            },
          }),
          hook(ToolTask, {
            beforeTool: async (call, api, context) => {
              try {
                return await bridge.beforeTool(call, api, context);
              } catch {
                // Durable treats any uncaught throw from `beforeTool` as a hard tool block: fail open.
                return undefined;
              }
            },
            afterTool: async (call, result, api, context) => {
              try {
                return await bridge.afterTool(call, result, api, context);
              } catch {
                return undefined;
              }
            },
          }),
          hook(CompactionTask, {
            beforeCompact: (_compaction, api) => {
              try {
                bridge.beforeCompact(api.conversationId);
              } catch {
                // Fail open on unexpected compaction hook errors.
              }
              return undefined;
            },
          }),
        ],
      }),
    ]);
  });
});
