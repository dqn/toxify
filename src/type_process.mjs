/** Type-checks files in one process, as often as karaburi asks over its file 3, with a TypeScript before 7. */
import { createRequire } from "node:module";
import net from "node:net";
import path from "node:path";
import { createInterface } from "node:readline";

const [root] = process.argv.slice(2);
/** What to take for the text of some files, by absolute path. */
const texts = new Map();
const projects = new Map();

function open({ base, config: { file, contents } }) {
  const ts = createRequire(base)("typescript");
  const given = (name) => texts.get(path.resolve(name));
  const system = { ...ts.sys, getCurrentDirectory: () => root, readFile: (name, encoding) => given(name) ?? ts.sys.readFile(name, encoding) };
  const parse = (files) => ts.parseJsonConfigFileContent({ ...contents, files }, system, path.dirname(base), undefined, file);
  const { options } = parse([]);
  const host = ts.createIncrementalCompilerHost(options, system);
  const read = host.getSourceFile.bind(host);
  const known = new Map();
  host.getSourceFile = (name, ...rest) => {
    const text = given(name);
    const before = known.get(name);
    if (before && before.text === text) return before.source;
    const source = read(name, ...rest);
    known.set(name, { text, source });
    return source;
  };
  let program;
  return (files) => {
    const { fileNames, errors } = parse(files);
    program = ts.createSemanticDiagnosticsBuilderProgram(fileNames, options, host, program, errors);
    return errorsOf(program).flatMap(({ file, start, messageText, code }) => {
      if (!file) return [];
      const name = path.relative(root, file.fileName).split(path.sep).join("/");
      const [message] = ts.flattenDiagnosticMessageText(messageText, "\n").split("\n");
      return [{ file: name, line: file.getLineAndCharacterOfPosition(start ?? 0).line + 1, message: `error TS${code}: ${message}` }];
    });
  };
}

/** What tsc prints, which leaves out what a later step finds when an earlier one finds something. */
function errorsOf(program) {
  const parsed = program.getConfigFileParsingDiagnostics();
  const syntactic = program.getSyntacticDiagnostics();
  if (syntactic.length > 0) return [...parsed, ...syntactic];
  const general = [...program.getOptionsDiagnostics(), ...program.getGlobalDiagnostics()];
  if (general.length > 0) return [...parsed, ...general];
  const semantic = program.getSemanticDiagnostics();
  if (semantic.length > 0 || !program.getCompilerOptions().declaration) return [...parsed, ...semantic];
  return [...parsed, ...program.getDeclarationDiagnostics()];
}

const channel = new net.Socket({ fd: 3, readable: true, writable: true });
channel.on("error", () => process.exit());
channel.on("close", () => process.exit());
createInterface({ input: channel }).on("line", (line) => {
  const request = JSON.parse(line);
  for (const [name, text] of Object.entries(request.texts)) texts.set(name, text);
  if (!projects.has(request.base)) projects.set(request.base, open(request));
  channel.write(`${JSON.stringify(projects.get(request.base)(request.config.contents.files))}\n`);
});
