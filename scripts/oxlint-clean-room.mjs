// Custom Oxlint JS plugin enforcing clean-room MIT hygiene in TypeScript/JS sources.
const HOME_PATH_PATTERN = /(?:^|[^a-zA-Z0-9_])(?:\/Users\/|\/home\/)[a-zA-Z0-9._-]+/;

const noHardcodedHomePathsRule = {
  meta: {
    type: "problem",
    docs: {
      description:
        "Disallow hardcoded macOS or Linux user home directory paths in clean-room MIT sources.",
    },
    messages: {
      hardcodedHome:
        "Hardcoded user home path detected ('{{match}}'); derive paths dynamically from os.homedir() or env.",
    },
  },
  create(context) {
    function inspect(node, rawText) {
      if (typeof rawText !== "string") return;
      const hit = HOME_PATH_PATTERN.exec(rawText);
      if (hit) {
        context.report({
          node,
          messageId: "hardcodedHome",
          data: { match: hit[0].trim() },
        });
      }
    }

    return {
      Literal(node) {
        if (typeof node.value === "string") {
          inspect(node, node.value);
        }
      },
      TemplateElement(node) {
        inspect(node, node.value?.raw ?? "");
      },
    };
  },
};

const plugin = {
  meta: {
    name: "clean-room",
  },
  rules: {
    "no-hardcoded-home-paths": noHardcodedHomePathsRule,
  },
};

export default plugin;
