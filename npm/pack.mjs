/**
 * Writes the npm packages: one for the program of each system, and the one that asks for them.
 *
 * usage: node npm/pack.mjs <programs> <packages>   (<programs> holds <platform>-<arch>/maomao)
 */
import fs from "node:fs";
import path from "node:path";

const [programs, packages] = process.argv.slice(2);
const project = path.resolve(import.meta.dirname, "..");
const version = /^version = "(.+)"$/m.exec(fs.readFileSync(path.join(project, "Cargo.toml"), "utf8"))[1];
const shared = {
  version,
  license: "MIT",
  repository: { type: "git", url: "git+https://github.com/dqn/maomao.git" },
};

function write(name, files, rest) {
  const dir = path.join(packages, name);
  fs.mkdirSync(dir, { recursive: true });
  for (const [to, from] of Object.entries({ LICENSE: "LICENSE", ...files })) {
    fs.mkdirSync(path.dirname(path.join(dir, to)), { recursive: true });
    fs.copyFileSync(path.resolve(project, from), path.join(dir, to));
  }
  fs.writeFileSync(path.join(dir, "package.json"), `${JSON.stringify({ name, ...shared, ...rest }, undefined, 2)}\n`);
  return dir;
}

const systems = fs.readdirSync(programs).sort();
for (const system of systems) {
  const [platform, arch] = system.split("-");
  const dir = write(`@dqn/maomao-${system}`, { "bin/maomao": path.resolve(programs, system, "maomao") }, {
    description: `The program of maomao for ${platform} ${arch}`,
    os: [platform],
    cpu: [arch],
    files: ["bin"],
    preferUnplugged: true,
  });
  fs.chmodSync(path.join(dir, "bin/maomao"), 0o755);
}
write("@dqn/maomao", { "README.md": "README.md", "maomao.mjs": "npm/maomao.mjs" }, {
  description: "Mutation testing for the lines you change, with Vitest or any other command",
  keywords: ["mutation-testing", "testing", "vitest", "test-quality"],
  type: "module",
  bin: { maomao: "maomao.mjs" },
  files: ["maomao.mjs"],
  engines: { node: "^22.15.0 || >=23.11.0" },
  optionalDependencies: Object.fromEntries(systems.map((system) => [`@dqn/maomao-${system}`, version])),
});
