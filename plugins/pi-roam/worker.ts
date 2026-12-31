// Native Pi Roam worker facet for FireClick (`fireclick.harness`).
// Routes every lifecycle hook (`beforeRequest`, `beforeTool`, `afterTool`, `beforeCompact`,
// `onRunEnd`) through `SessionHarness` + `MachineProcesses` onto the conversation's active
// `ExecutionEnv`, so both local and remote SSH sessions (containers, remote dev boxes, etc.)
// invoke the working machine's `fireclick` binary and project store directly.
import { type Context, contribute, defineFacet, withCancel } from "@earendil-works/pi-roam/v1";
import { conversationKey } from "@earendil-works/pi-roam/v1/harness";
import {
  CompactionTask,
  clampThinkingLevel,
  defineExtension,
  GenerationTask,
  hook,
  type JsonObject,
  ToolTask,
  WorkerRuntime,
} from "@earendil-works/pi-roam/v1/worker";
import { MachineProcesses } from "@earendil-works/pi-roam/v1/worker/environments";
import { HarnessPlugins, SessionHarness } from "@earendil-works/pi-roam/v1/worker/harness";
import {
  FireclickRoamBridge,
  type RoamExecutionEnv,
  type RoamMachineProcessStarter,
  type RoamMessage,
  type RoamToolExecutionResult,
} from "./core.ts";
import { fireclickPlugin } from "./plugin.ts";

const TURN_BRIEF_MEMO = fireclickPlugin.id("turn-brief");

export default defineFacet((host) => {
  contribute(host, fireclickPlugin.id("hooks"), (part) => {
    const harnesses = part.registry(SessionHarness);
    const processes = part.registry(MachineProcesses);
    const sessionId = part.registry(WorkerRuntime).value.session;

    const bridge = new FireclickRoamBridge<Context>({
      sessionId,
      memoKey: TURN_BRIEF_MEMO,
      withCancel,
      clampThinkingLevel: (model, level) =>
        clampThinkingLevel(model as Parameters<typeof clampThinkingLevel>[0], level),
      resolveEnv: async (conversationId, context) => {
        const open = harnesses.value;
        if (open === undefined || open.closing) return undefined;
        const location = await open.location(conversationKey(conversationId), context);
        if (location === undefined) return undefined;
        const env = await open.env(location, context);
        return env as unknown as RoamExecutionEnv<Context> | undefined;
      },
      getStarter: () =>
        processes.value as unknown as RoamMachineProcessStarter<Context> | undefined,
    });

    part.contribute(HarnessPlugins, [
      defineExtension({
        name: fireclickPlugin.id("hooks"),
        hooks: [
          hook(GenerationTask, {
            beforeRequest: async (request, api, context) => {
              const updated = await bridge.beforeRequest(
                { messages: request.messages as readonly RoamMessage[] },
                api,
                context,
              );
              if (updated === undefined) return undefined;
              return { messages: updated.messages as typeof request.messages };
            },
            onRunEnd: async (end, api, context) => {
              await bridge.onRunEnd(end, api, context);
            },
          }),
          hook(ToolTask, {
            beforeTool: async (call, api, context) => {
              const res = await bridge.beforeTool(call, api, context);
              if (res === undefined) return undefined;
              return res as { readonly arguments?: JsonObject; readonly block?: string };
            },
            afterTool: async (call, result, api, context) => {
              const updated = await bridge.afterTool(
                call,
                result as RoamToolExecutionResult,
                api,
                context,
              );
              return updated as typeof result | undefined;
            },
          }),
          hook(CompactionTask, {
            beforeCompact: (_compaction, api) => {
              bridge.beforeCompact(api.conversationId);
              return undefined;
            },
          }),
        ],
      }),
    ]);
  });
});
