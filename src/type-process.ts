/** Type-checks files in one process, as often as its parent asks, with a TypeScript before 7. */
import { createRequire } from "node:module";
import path from "node:path";
import type { BuilderProgram, SemanticDiagnosticsBuilderProgram, SourceFile } from "typescript6";
import { configFor, type TypeError } from "./typecheck.ts";

/** The files to check, with what to take for the text of some, all by absolute path. */
export type TypeRequest = { base: string; files: string[]; texts: Record<string, string> };

const [root] = process.argv.slice(2) as [string];
let texts: TypeRequest["texts"] = {};
const projects = new Map<string, (files: string[]) => TypeError[]>();

function open(base: string): (files: string[]) => TypeError[] {
  const ts = createRequire(base)("typescript") as typeof import("typescript6");
  const given = (name: string) => texts[path.resolve(name)];
  const system = { ...ts.sys, getCurrentDirectory: () => root, readFile: (name: string, encoding?: string) => given(name) ?? ts.sys.readFile(name, encoding) };
  const { file, contents } = configFor(base);
  const parse = (files: string[]) => ts.parseJsonConfigFileContent(contents(files), system, path.dirname(base), undefined, file);
  const { options } = parse([]);
  const host = ts.createIncrementalCompilerHost(options, system);
  const read = host.getSourceFile.bind(host);
  const known = new Map<string, { text: string | undefined; source: SourceFile | undefined }>();
  host.getSourceFile = (name, ...rest) => {
    const text = given(name);
    const before = known.get(name);
    if (before && before.text === text) return before.source;
    const source = read(name, ...rest);
    known.set(name, { text, source });
    return source;
  };
  let program: SemanticDiagnosticsBuilderProgram | undefined;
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
function errorsOf(program: BuilderProgram) {
  const parsed = program.getConfigFileParsingDiagnostics();
  const syntactic = program.getSyntacticDiagnostics();
  if (syntactic.length > 0) return [...parsed, ...syntactic];
  const general = [...program.getOptionsDiagnostics(), ...program.getGlobalDiagnostics()];
  if (general.length > 0) return [...parsed, ...general];
  const semantic = program.getSemanticDiagnostics();
  if (semantic.length > 0 || !program.getCompilerOptions().declaration) return [...parsed, ...semantic];
  return [...parsed, ...program.getDeclarationDiagnostics()];
}

process.on("disconnect", () => process.exit());
process.on("message", (request: TypeRequest) => {
  texts = request.texts;
  if (!projects.has(request.base)) projects.set(request.base, open(request.base));
  process.send!(projects.get(request.base)!(request.files));
});
