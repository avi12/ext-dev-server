//! The Bun program the hot compiler runs. It answers one JSON request per stdin line with one JSON
//! reply per stdout line, compiling with the project's own `svelte/compiler`:
//!
//! - `bundle`: the page's whole module graph as one ES module, every `.svelte` file compiled with
//!   `hmr: true`. Each component registers the namespaces it imports, so a later update can be
//!   linked to the very modules the page already runs.
//! - `update`: one evaluable expression per changed component, which runs the recompiled component
//!   against the registered imports and hands it to the old one's accept handler: Svelte swaps the
//!   component in place and every other component keeps its state.

/// The program, run with `bun -e` from the project root.
pub(super) const PROGRAM: &str = r#"
const root = process.cwd();
const fs = require("node:fs");
const path = require("node:path");
const { compile, compileModule } = await import(Bun.resolveSync("svelte/compiler", path.join(root, "package.json")));
const HOT = "globalThis.__extDevHot";
const IMPORT_PATTERN = /^import\s+(?:([\w$]+)\s*(?:,\s*)?)?(?:\*\s*as\s+([\w$]+)|\{([^}]*)\})?\s*(?:from\s*)?(['"])([^'"]+)\4;?/gm;
const IMPORTS_DECLARATION = /export\s*\{([^}]*)\}\s*from\s*'([^']+)'/g;
const IMPORTED_NAMES = /import\s*(type\s+)?\{([^}]*)\}\s*from\s*["']#imports["']/g;
const TYPE_ONLY_NAME = /^type\s/;
const BARREL_SUFFIX = ".imports";
const RAW_QUERY = "?raw";
const NEWLINE = String.fromCharCode(10);
const RUNTIME = `${HOT} ??= (() => {
  const modules = new Map();
  const entry = id => {
    let module = modules.get(id);
    if (!module) {
      module = { deps: {}, accept: null, disposers: [], data: {} };
      modules.set(id, module);
    }
    return module;
  };
  return {
    hot(id) {
      const module = entry(id);
      return {
        data: module.data,
        accept(callback) { module.accept = callback ?? (() => {}); },
        dispose(callback) { module.disposers.push(callback); },
        invalidate() { module.accept = null; },
      };
    },
    register(id, deps) { entry(id).deps = deps; },
    apply(id, specifiers, factory) {
      const module = modules.get(id);
      if (!module?.accept) return "no boundary";
      const missing = specifiers.find(specifier => !(specifier in module.deps));
      if (missing !== undefined) return "a new import of " + missing;
      const accept = module.accept;
      for (const dispose of module.disposers.splice(0)) dispose(module.data);
      const exports = {};
      factory(specifier => module.deps[specifier], exports);
      accept(exports);
      return "ok";
    },
  };
})();`;

const moduleId = file => path.relative(root, path.resolve(root, file)).replaceAll("\\", "/");

function compileSvelte(file) {
  const source = fs.readFileSync(file, "utf8");
  const filename = moduleId(file);
  if (file.endsWith(".svelte")) {
    return compile(source, { filename, hmr: true, dev: true, generate: "client", css: "injected" }).js.code;
  }
  const script = file.endsWith(".ts") ? new Bun.Transpiler({ loader: "ts" }).transformSync(source) : source;
  return compileModule(script, { filename, dev: true, generate: "client" }).js.code;
}

const specifiersOf = code => [...new Set([...code.matchAll(IMPORT_PATTERN)].map(match => match[5]))];
const hotHandle = (code, id) => code.replaceAll("import.meta.hot", `${HOT}.hot(${JSON.stringify(id)})`);

function forBundle(file, code) {
  const id = moduleId(file);
  const specifiers = specifiersOf(code);
  const namespaces = specifiers.map((specifier, i) => `import * as __extDevDep${i} from ${JSON.stringify(specifier)};`);
  const registry = specifiers.map((specifier, i) => `${JSON.stringify(specifier)}: __extDevDep${i}`).join(", ");
  const registration = `${HOT}.register(${JSON.stringify(id)}, { ${registry} });`;
  return [...namespaces, hotHandle(code, id), registration].join(NEWLINE);
}

const namedBindings = list => list.split(",").map(item => item.trim()).filter(Boolean).map(item => item.replace(/\s+as\s+/, ": ")).join(", ");

function forUpdate(file, code, env) {
  const id = moduleId(file);
  const specifiers = specifiersOf(code);
  const bindings = [];
  const body = code.replace(IMPORT_PATTERN, (_statement, fallback, namespace, named, _quote, specifier) => {
    const source = `__extDevImport(${JSON.stringify(specifier)})`;
    if (fallback) bindings.push(`const ${fallback} = ${source}.default;`);
    if (namespace) bindings.push(`const ${namespace} = ${source};`);
    if (named) bindings.push(`const { ${namedBindings(named)} } = ${source};`);
    return "";
  }).replace(/^export default\s+([\w$]+);?$/m, "__extDevExports.default = $1;");
  if (/^export\s/m.test(body)) throw new Error(`${id} exports more than its component`);
  // An expression is no module, so what the bundle defines is written in here
  const defined = hotHandle(body, id).replaceAll("import.meta.env", () => `(${JSON.stringify(env)})`);
  const factory = [...bindings, defined].join(NEWLINE);
  // A page running the built script has no runtime, which answers nothing and so reloads it
  return `${HOT}?.apply(${JSON.stringify(id)}, ${JSON.stringify(specifiers)}, (__extDevImport, __extDevExports) => {${NEWLINE}${factory}${NEWLINE}})`;
}

function aliases() {
  const wxtDirectory = path.join(root, ".wxt");
  const tsconfig = path.join(wxtDirectory, "tsconfig.json");
  if (!fs.existsSync(tsconfig)) return [];
  const { compilerOptions } = JSON.parse(fs.readFileSync(tsconfig, "utf8"));
  return Object.entries(compilerOptions?.paths ?? {}).map(([key, [target]]) => ({
    prefix: key.replace(/\*$/, ""),
    isWildcard: key.endsWith("*"),
    base: path.resolve(wxtDirectory, target.replace(/\*$/, "")),
  }));
}

function importsBarrel(importer) {
  const declarations = fs.readFileSync(path.join(root, ".wxt/types/imports-module.d.ts"), "utf8");
  const sourceOf = new Map();
  for (const [, names, source] of declarations.matchAll(IMPORTS_DECLARATION)) {
    for (const name of names.split(",")) sourceOf.set(name.trim(), source);
  }
  // Types have no value to export, so `import type { ... }` and `type X` names are left out
  const wanted = [...fs.readFileSync(importer, "utf8").matchAll(IMPORTED_NAMES)]
    .filter(([, typeOnly]) => !typeOnly)
    .flatMap(([, , names]) => names.split(","))
    .map(item => item.trim())
    .filter(item => item && !TYPE_ONLY_NAME.test(item))
    .map(item => item.split(/\s+as\s+/)[0])
    .filter(name => sourceOf.has(name));
  return wanted.map(name => `export { ${name} } from ${JSON.stringify(sourceOf.get(name))};`).join(NEWLINE);
}

function hotPlugin(modules) {
  return {
    name: "ext-dev-hot",
    setup(build) {
      const table = aliases();
      const aliasOf = specifier => table.find(({ prefix, isWildcard }) => (isWildcard ? specifier.startsWith(prefix) : specifier === prefix));
      const resolveFrom = (specifier, importer) => {
        const alias = aliasOf(specifier);
        const target = alias ? path.join(alias.base, specifier.slice(alias.prefix.length)) : specifier;
        return Bun.resolveSync(target, path.dirname(importer));
      };
      // Vite's "?raw" hands back a file's text; registered first, so an aliased one keeps its query
      build.onResolve({ filter: /\?raw$/ }, ({ path: specifier, importer }) => ({
        path: resolveFrom(specifier.slice(0, -RAW_QUERY.length), importer),
        namespace: "ext-dev-raw",
      }));
      build.onLoad({ filter: /.*/, namespace: "ext-dev-raw" }, ({ path: file }) => ({
        contents: `export default ${JSON.stringify(fs.readFileSync(file, "utf8"))};`,
        loader: "js",
      }));
      build.onResolve({ filter: /^[@~]/ }, ({ path: specifier, importer }) => {
        if (!aliasOf(specifier)) return undefined;
        return { path: resolveFrom(specifier, importer) };
      });
      build.onResolve({ filter: /^#imports$/ }, ({ importer }) => ({ path: importer + BARREL_SUFFIX, namespace: "ext-dev-imports" }));
      build.onLoad({ filter: /.*/, namespace: "ext-dev-imports" }, ({ path: barrel }) => ({
        contents: importsBarrel(barrel.slice(0, -BARREL_SUFFIX.length)),
        loader: "js",
        resolveDir: root,
      }));
      // The page's own stylesheets stay linked from its HTML, and swap in place
      build.onLoad({ filter: /\.css$/ }, () => ({ contents: "", loader: "js" }));
      build.onLoad({ filter: /\.svelte(\.[jt]s)?$/ }, ({ path: file }) => {
        modules.push(moduleId(file));
        return { contents: forBundle(file, compileSvelte(file)), loader: "js" };
      });
    },
  };
}

// What WXT's build reads right now: the dotenv files, expanded by the dotenv-expand WXT itself uses,
// under the non-empty variables of this process, which Bun is told to leave as it got them
function dotenv(envFiles) {
  const { parseEnv } = require("node:util");
  const files = envFiles.toReversed().map(file => path.join(root, file)).filter(file => fs.existsSync(file));
  const parsed = Object.assign({}, ...files.map(file => parseEnv(fs.readFileSync(file, "utf8"))));
  const set = Object.fromEntries(Object.entries(process.env).filter(([, value]) => value));
  try {
    const wxt = path.dirname(Bun.resolveSync("wxt", root));
    require(Bun.resolveSync("dotenv-expand", wxt)).expand({ parsed, processEnv: { ...set } });
  } catch {}
  return { ...parsed, ...set };
}

function environment({ browser, manifestVersion, envFiles }) {
  const variables = Object.fromEntries(Object.entries(dotenv(envFiles)).filter(([name]) => /^(WXT|VITE)_/.test(name)));
  return {
    ...variables,
    MODE: "development",
    DEV: true,
    PROD: false,
    SSR: false,
    BROWSER: browser,
    MANIFEST_VERSION: manifestVersion,
    CHROME: browser === "chrome",
    FIREFOX: browser === "firefox",
    EDGE: browser === "edge",
    OPERA: browser === "opera",
    SAFARI: browser === "safari",
  };
}

let bundledEnvironment;

async function bundle({ entry, ...target }) {
  const modules = [];
  bundledEnvironment = environment(target);
  const built = await Bun.build({
    entrypoints: [entry],
    root,
    target: "browser",
    format: "esm",
    conditions: ["development", "browser"],
    sourcemap: "inline",
    banner: RUNTIME,
    define: { "import.meta.env": JSON.stringify(bundledEnvironment) },
    plugins: [hotPlugin(modules)],
    throw: false,
  });
  if (!built.success) throw new Error(built.logs.map(String).join(NEWLINE));
  const output = built.outputs.find(candidate => candidate.kind === "entry-point");
  const code = await output.text();
  return { body: Buffer.from(code).toString("base64"), modules };
}

const update = ({ files }) => ({ expressions: files.map(file => forUpdate(file, compileSvelte(file), bundledEnvironment)) });
const handlers = { bundle, update };

for await (const line of console) {
  if (!line.trim()) continue;
  const { id, kind, ...request } = JSON.parse(line);
  try {
    console.log(JSON.stringify({ id, ok: await handlers[kind](request) }));
  } catch (error) {
    console.log(JSON.stringify({ id, error: String(error?.message ?? error) }));
  }
}
"#;
