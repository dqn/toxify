export type FileKind = "source" | "test" | "support" | "other";

const TEST = /\.(test|spec)\.[cm]?[jt]sx?$/;
const TYPE_TEST = /\.(test|spec)-d\.[cm]?tsx?$/;
const SUPPORT_DIR = /(^|\/)_*(tests?|specs?|mocks?|fixtures?|snapshots?|e2e|tests?[-_](helpers?|utils?|fixtures?|support))_*\//;
const SUPPORT_FILE = /(^|\/)tests?[-_](helpers?|utils?|fixtures?|support)\.[cm]?[jt]sx?$/;
const OTHER = [
  /(^|\/)\./,
  /\.mdx?$/,
  /(^|\/)(package\.json|package-lock\.json|npm-shrinkwrap\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml|yarn\.lock|bun\.lockb?)$/,
  /(^|\/)tsconfig[^/]*\.json$/,
  /\.config\.[cm]?[jt]s$/,
];

/** Whether a test may act on real services, going by its directory. */
export const isE2e = (name: string) => /(^|\/)e2e\//.test(name);

/** What a changed file is: only `source` files are reverted, unless an option says otherwise. */
export function fileKind(name: string): FileKind {
  if (OTHER.some((pattern) => pattern.test(name))) return "other";
  if (TEST.test(name)) return "test";
  if (TYPE_TEST.test(name) || SUPPORT_DIR.test(name) || SUPPORT_FILE.test(name)) return "support";
  return "source";
}
