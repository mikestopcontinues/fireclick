// Custom Oxlint JS plugin enforcing clean-room MIT hygiene in TypeScript/JS sources.
const HOME_PATH_PATTERN = /(?:^|[^a-zA-Z0-9_])(?:\/Users\/|\/home\/)[a-zA-Z0-9._-]+/;
const LEGACY_FABRIKIT_PATTERN = /\bFABRIKIT_[A-Z0-9_]*/;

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
      Program() {
        const comments = context.sourceCode?.getAllComments?.() ?? [];
        for (const comment of comments) {
          inspect(comment, comment.value);
        }
      },
      Literal(node) {
        if (typeof node.value === "string") {
          inspect(node, node.value);
        } else if (typeof node.regex?.pattern === "string") {
          inspect(node, node.regex.pattern);
        }
      },
      TemplateElement(node) {
        inspect(node, node.value?.raw ?? "");
      },
    };
  },
};

const noLegacyFabrikitRule = {
  meta: {
    type: "problem",
    docs: {
      description: "Disallow legacy vendor-prefixed identifiers in clean-room fireclick sources.",
    },
    messages: {
      legacyFabrikit:
        "Legacy identifier '{{match}}' detected; use FIRECLICK_* equivalents instead.",
    },
  },
  create(context) {
    function inspect(node, rawText) {
      if (typeof rawText !== "string") return;
      const hit = LEGACY_FABRIKIT_PATTERN.exec(rawText);
      if (hit) {
        context.report({
          node,
          messageId: "legacyFabrikit",
          data: { match: hit[0] },
        });
      }
    }

    return {
      Program() {
        const comments = context.sourceCode?.getAllComments?.() ?? [];
        for (const comment of comments) {
          inspect(comment, comment.value);
        }
      },
      Identifier(node) {
        inspect(node, node.name);
      },
      Literal(node) {
        if (typeof node.value === "string") {
          inspect(node, node.value);
        } else if (typeof node.regex?.pattern === "string") {
          inspect(node, node.regex.pattern);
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
    "no-legacy-fabrikit": noLegacyFabrikitRule,
  },
};

export default plugin;
