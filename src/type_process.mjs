/** Tells which changes to files make their types worse, in one process, as often as maomao asks over its
 *  file 3, with a TypeScript before 7. */
import { createRequire } from "node:module";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import v8 from "node:v8";

// Each check leaves much behind. This takes a third less memory, and no more time.
v8.setFlagsFromString("--heap-growing-percent=30");

const [root] = process.argv.slice(2);
/** What to take for the text of some files as they are, by absolute path. */
const texts = new Map();
const projects = new Map();

/** What is known of the files without a change. It is asked for only as far as a change needs it. */
class Before {
  #ts;
  #host;
  #known = new Map();

  constructor(ts, host, program) {
    this.#ts = ts;
    this.#host = host;
    this.program = program;
  }

  #once(key, make) {
    if (!this.#known.has(key)) this.#known.set(key, make());
    return this.#known.get(key);
  }

  /** `kind` names a method of a program that gives diagnostics. */
  errors(kind, name) {
    return this.#once(`${kind} ${name}`, () => keysOf(this.#ts, this.program[kind](name && this.program.getSourceFile(name))));
  }

  shape(name) {
    return this.#once(`shape ${name}`, () => shapeOf(this.program, name));
  }

  /** The errors that name no file, which stop tsc before it checks one. It prints none when a file does not parse. */
  stopping() {
    return this.#once("stopping", () => {
      if (this.errors("getSyntacticDiagnostics").size > 0) return [];
      const found = [...this.program.getOptionsDiagnostics(), ...this.program.getGlobalDiagnostics()];
      return [...new Set(found.filter(({ file }) => !file).map((diagnostic) => messageOf(this.#ts, diagnostic)))];
    });
  }

  /** The other files that depend on a file, the given ones first, since those are the likeliest to break. */
  dependents(name, given) {
    return this.#once(`dependents ${name}`, () => {
      const builder = this.#ts.createSemanticDiagnosticsBuilderProgram(this.program, this.#host);
      const { fileName } = this.program.getSourceFile(name);
      const all = this.program.getSourceFiles();
      // It tells all files for one whose declarations are global, which every file can depend on.
      const isGlobal = builder.getAllDependencies(this.program.getSourceFile(name)).length === all.length;
      const found = all.filter((file) => file.fileName !== fileName && (isGlobal || builder.getAllDependencies(file).includes(fileName)));
      const [first, others] = [true, false].map((isGiven) => found.filter((file) => given.includes(file.fileName) === isGiven));
      return [...first, ...others].map((file) => file.fileName);
    });
  }
}

/** What has types of the same shape count as different ones, in the declarations of a file. */
const IS_NOMINAL = /\b(private|protected|enum|unique symbol)\b|#private/;
/** What the files are called that stand for a file with one of several texts. */
const copyOf = (file, index) => file.replace(/(\.[cm]?[jt]sx?)$/, `.maomao-${index}$1`);
const withoutCopy = (text, index) => text?.replaceAll(`.maomao-${index}`, "");

/** The declarations that other files see, or undefined when that cannot be told. */
function shapeOf(program, name) {
  let shape;
  const write = (_name, text, _mark, _onError, _files, data) => (shape = data?.diagnostics?.length ? undefined : text);
  // The last argument has it write them whatever the options are, as TypeScript does for its own incremental builds.
  program.emit(program.getSourceFile(name), write, undefined, true, undefined, true);
  return shape;
}

/** What tells the errors in files from each other, as the output of tsc does: the file and the line of each, and the rest. */
function partsOf(ts, diagnostics) {
  return diagnostics.flatMap(({ file, start, messageText, code }) => {
    if (!file) return [];
    const [message] = ts.flattenDiagnosticMessageText(messageText, "\n").split("\n");
    return [[file.fileName, file.getLineAndCharacterOfPosition(start ?? 0).line, code, message]];
  });
}

/** What tsc prints of an error after where it is. */
function messageOf(ts, { messageText, code }) {
  return `error TS${code}: ${ts.flattenDiagnosticMessageText(messageText, "\n").split("\n")[0]}`;
}

function keysOf(ts, diagnostics) {
  return new Set(partsOf(ts, diagnostics).map((parts) => JSON.stringify(parts)));
}

/** Tells which lines of a file a line of its changed text can be, since a change that joins or drops lines moves the
 *  errors below it: the same line above where the two differ, as far up or down as the rest moved below that, and each of
 *  the lines between. */
function movedLines(old, changed) {
  const linesOf = (source) => source.getLineStarts().map((start, index, starts) => source.text.slice(start, starts[index + 1]));
  const [from, to] = [linesOf(old), linesOf(changed)];
  const most = Math.min(from.length, to.length);
  let above = 0;
  while (above < most && from[above] === to[above]) above += 1;
  let below = 0;
  while (below < most - above && from.at(-1 - below) === to.at(-1 - below)) below += 1;
  return (line) => {
    if (line < above) return [line];
    if (line >= to.length - below) return [line + from.length - to.length];
    return Array.from({ length: from.length - below - above }, (_, index) => above + index);
  };
}

/** The files that a config takes, the configs that it refers to, and its `rootDir`, as `tsc --showConfig` prints them. */
function taken(config) {
  const ts = createRequire(config)("typescript");
  const parsed = ts.getParsedCommandLineOfConfigFile(config, undefined, { ...ts.sys, onUnRecoverableConfigFileDiagnostic: () => {} });
  const references = (parsed?.projectReferences ?? []).map((reference) => ({ path: ts.resolveProjectReferencePath(reference) }));
  return { files: parsed?.fileNames ?? [], references, compilerOptions: { rootDir: parsed?.options.rootDir } };
}

function open({ base, config: { file: config, contents } }) {
  const ts = createRequire(base)("typescript");
  let changed;
  /** The texts of files that are not there. */
  let copies = new Map();
  const given = (name) => {
    const full = path.resolve(name);
    return full === changed?.file ? changed.text : (copies.get(full) ?? texts.get(full));
  };
  const system = { ...ts.sys, getCurrentDirectory: () => root, readFile: (name, encoding) => given(name) ?? ts.sys.readFile(name, encoding) };
  const parse = (files) => ts.parseJsonConfigFileContent({ ...contents, files }, system, path.dirname(base), undefined, config);
  let { options } = parse([]);
  const sources = new Map();
  /** It remembers which files there are. */
  const createHost = () => {
    const created = ts.createIncrementalCompilerHost(options, system);
    const read = created.getSourceFile.bind(created);
    created.getSourceFile = (name, ...rest) => {
      if (path.resolve(name) === changed?.file || copies.has(path.resolve(name))) return read(name, ...rest);
      if (!sources.has(name)) sources.set(name, read(name, ...rest));
      return sources.get(name);
    };
    return created;
  };
  let host = createHost();
  const create = (files, oldProgram) => {
    const { fileNames, errors } = parse(files);
    const make = () => ts.createProgram({ rootNames: fileNames, options, host, oldProgram, configFileParsingDiagnostics: errors });
    const program = make();
    // tsc checks nothing when one of the files is outside the `rootDir` of the project, as a test can be.
    if (!program.getOptionsDiagnostics().some(({ code }) => code === 6059)) return program;
    options = { ...options, rootDir: root };
    return make();
  };

  let last;
  /** Only the last one stays, since each takes much memory. */
  const beforeFor = (files) => {
    const key = files.join("\0");
    if (last?.key !== key) last = { key, before: new Before(ts, host, create(files, last?.before.program)) };
    return last.before;
  };

  /** Whether tsc prints an error for the change that it does not print without it. */
  const worsens = (before, files, file) => {
    const after = create(files, before.program);
    const source = after.getSourceFile(file);
    if (!source) return false;
    const linesBefore = movedLines(before.program.getSourceFile(file), source);
    const isNew = (diagnostics, known) =>
      partsOf(ts, diagnostics).some(([name, line, ...rest]) => {
        const lines = name === source.fileName ? linesBefore(line) : [line];
        return !lines.some((was) => known.has(JSON.stringify([name, was, ...rest])));
      });
    // It leaves out what a later step finds when an earlier one finds something.
    const syntactic = after.getSyntacticDiagnostics(source);
    const already = before.errors("getSyntacticDiagnostics");
    if (syntactic.length > 0 || already.size > 0) return isNew(syntactic, already);
    const general = ["getOptionsDiagnostics", "getGlobalDiagnostics"].map((kind) => [after[kind](), before.errors(kind)]);
    if (general.some(([found]) => found.length > 0)) return general.some(([found, known]) => isNew(found, known));

    const isWorse = (kind, name) => {
      const found = after.getSourceFile(name);
      return found !== undefined && isNew(after[kind](found), before.errors(kind, name));
    };
    if (isWorse("getSemanticDiagnostics", file)) return true;
    const shape = shapeOf(after, file);
    const affected = [file];
    // What depends on the file sees nothing of it but its declarations.
    if (shape === undefined || shape !== before.shape(file)) affected.push(...before.dependents(file, files));
    if (affected.some((name) => isWorse("getSemanticDiagnostics", name))) return true;
    if (!options.declaration || !affected.some((name) => isWorse("getDeclarationDiagnostics", name))) return false;
    return after.getSemanticDiagnostics().length === 0;
  };

  /** Whether tsc prints an error for each of several texts of a file that it does not print without the change, or null
   *  where that takes a check by itself. Each is a file of its own in one program, which finds out only once what they
   *  share: most of what a check takes. */
  const worsenEach = (before, ambient, file, all) => {
    const unknown = all.map(() => null);
    const original = before.program.getSourceFile(file);
    const kinds = ["getSyntacticDiagnostics", "getOptionsDiagnostics", "getGlobalDiagnostics"];
    if (!original || before.stopping().length > 0 || kinds.some((kind) => before.errors(kind).size > 0)) return unknown;
    // What it declares for all files would be there many times.
    if (!original.externalModuleIndicator || original.moduleAugmentations?.length > 0 || original.ambientModuleNames?.length > 0) return unknown;
    const names = all.map((_, index) => copyOf(file, index));
    copies = new Map(names.map((name, index) => [name, all[index]]));
    try {
      const program = create([...names, ...ambient], before.program);
      // What the file uses can use the file as it is, which a copy is to agree with.
      const isCircular = program.getSourceFile(file) !== undefined;
      if (isCircular && IS_NOMINAL.test(before.shape(file) ?? "enum")) return unknown;
      if ([program.getOptionsDiagnostics(), program.getGlobalDiagnostics()].some((found) => found.length > 0)) return unknown;
      return names.map((name, index) => {
        const source = program.getSourceFile(name);
        if (!source) return null;
        if (program.getSyntacticDiagnostics(source).length > 0) return true;
        if (source.moduleAugmentations?.length > 0 || source.ambientModuleNames?.length > 0 || !source.externalModuleIndicator) return null;
        const linesBefore = movedLines(original, source);
        const isNew = (kind) => {
          const known = before.errors(kind, file);
          return partsOf(ts, program[kind](source)).some(([, line, code, message]) =>
            linesBefore(line).every((was) => !known.has(JSON.stringify([original.fileName, was, code, withoutCopy(message, index)]))),
          );
        };
        const shape = withoutCopy(shapeOf(program, name), index);
        const isSameShape = shape !== undefined && shape === before.shape(file);
        if (isCircular && !isSameShape) return null;
        // How it prints a type that was wrong before can depend on what else there is.
        if (isNew("getSemanticDiagnostics")) return before.errors("getSemanticDiagnostics", file).size > 0 ? null : true;
        // What others see of it is for a check of its own.
        if (!isSameShape) return null;
        return options.declaration && isNew("getDeclarationDiagnostics") ? null : false;
      });
    } finally {
      copies = new Map();
    }
  };

  /** What tsc prints for some of the files that it checks, as they are now. */
  const errorsIn = (files, names) => {
    // Without the last program, since files can have come and gone.
    let program = create(files);
    // tsc checks nothing when one of the files is JavaScript that the options do not allow. So once more with the
    // files that the program took.
    if (program.getOptionsDiagnostics().some(({ code }) => code === 6504)) {
      [files, names] = [files, names].map((all) => all.filter((name) => program.getSourceFile(name)));
      program = create(files);
    }
    const each = (kind) => names.flatMap((name) => program[kind](program.getSourceFile(name)));
    // It leaves out what a later step finds when an earlier one finds something.
    const steps = [
      () => program.getSyntacticDiagnostics(),
      () => [...program.getOptionsDiagnostics(), ...program.getGlobalDiagnostics()],
      () => each("getSemanticDiagnostics"),
      () => {
        const found = options.declaration ? each("getDeclarationDiagnostics") : [];
        return found.length === 0 || program.getSemanticDiagnostics().length > 0 ? [] : found;
      },
    ];
    let found = [];
    for (const step of steps) if (found.length === 0) found = step();
    return ts.sortAndDeduplicateDiagnostics(found).map((diagnostic) => {
      const { file, start } = diagnostic;
      // One that names no file is one of the config, and stops tsc before it checks a file.
      const line = file ? file.getLineAndCharacterOfPosition(start ?? 0).line + 1 : 0;
      return { file: file ? path.resolve(root, file.fileName) : config, line, message: messageOf(ts, diagnostic) };
    });
  };

  return ({ config: { contents: { files } }, file, text, importers, all, errors, changed: others = [] }) => {
    changed = undefined;
    if (errors) {
      if (others.length > 0) host = createHost();
      for (const name of others) sources.delete(name);
      return errorsIn(files, errors).filter((error) => error.file === config || errors.includes(error.file));
    }
    const before = beforeFor(files);
    if (all) return { each: worsenEach(before, files.filter((name) => name !== file && !importers.includes(name)), file, all) };
    const stopping = before.stopping();
    const isWorse = () => {
      if (!before.program.getSourceFile(file)) return false;
      if (text === null) {
        before.errors("getSemanticDiagnostics", file);
        before.shape(file);
        return false;
      }
      changed = { file, text };
      return worsens(before, files, file);
    };
    return { isWorse: isWorse(), stopping };
  };
}

/** How many such processes a third of the memory holds, as the workers that load tests count themselves. */
function fits() {
  const limit = process.constrainedMemory?.() || Infinity;
  return Math.max(1, Math.floor(Math.min(os.totalmem(), limit) / 3 / (process.resourceUsage().maxRSS * 1024)));
}

const channel = new net.Socket({ fd: 3, readable: true, writable: true });
channel.on("error", () => process.exit());
channel.on("close", () => process.exit());
const answer = (request) => {
  if (request.taken) return taken(request.taken);
  if (!projects.has(request.base)) projects.set(request.base, open(request));
  const found = projects.get(request.base)(request);
  return request.errors ? found : { ...found, fits: fits() };
};
createInterface({ input: channel }).on("line", (line) => {
  const request = JSON.parse(line);
  for (const [name, text] of Object.entries(request.texts ?? {})) texts.set(name, text);
  // One that only gives texts takes no answer.
  if (request.taken || request.base) channel.write(`${JSON.stringify(answer(request))}\n`);
});
