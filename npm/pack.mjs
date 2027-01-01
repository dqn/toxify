/**
 * Writes the npm packages: one for the program of each system, and the one that asks for them.
 *
 * usage: node npm/pack.mjs <programs> <packages>   (<programs> holds <platform>-<arch>/toxify)
 */
import fs from "node:fs";
import path from "node:path";

const [programs, packages] = process.argv.slice(2);
const project = path.resolve(import.meta.dirname, "..");
const version = /^version = "(.+)"$/m.exec(fs.readFileSync(path.join(project, "Cargo.toml"), "utf8"))[1];
const shared = {
  version,
  license: "MIT",
  repository: { type: "git", url: "git+https://github.com/dqn/toxify.git" },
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
  const dir = write(`toxify-${system}`, { "bin/toxify": path.resolve(programs, system, "toxify") }, {
    description: `The program of toxify for ${platform} ${arch}`,
    os: [platform],
    cpu: [arch],
    files: ["bin"],
    preferUnplugged: true,
  });
  fs.chmodSync(path.join(dir, "bin/toxify"), 0o755);
}
write("toxify", { "README.md": "README.md", "toxify.mjs": "npm/toxify.mjs" }, {
  description: "Find the tests a change adds that pass without the change, and the lines and parts of lines that no test notices",
  keywords: ["mutation-testing", "testing", "vitest", "test-quality"],
  type: "module",
  bin: { toxify: "toxify.mjs" },
  files: ["toxify.mjs"],
  engines: { node: "^22.15.0 || >=23.11.0" },
  optionalDependencies: Object.fromEntries(systems.map((system) => [`toxify-${system}`, version])),
});
