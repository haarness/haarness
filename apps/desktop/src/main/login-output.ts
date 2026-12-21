/**
 * The lines `haarness login --json` prints: where to sign in, then, once the
 * account is signed in, that the sign-in is complete. The command may go on for
 * a few seconds after "complete" (it sends the usage report that links this
 * install to the account); nothing needs to wait for it.
 */
export type LoginEvent = { type: "login"; url: string; code?: string } | { type: "complete" };

/** Reads one line; throws when it is not the command's own JSON or names an unsafe sign-in address. */
export function loginEvent(line: string): LoginEvent | undefined {
  const value = JSON.parse(line);
  if (value?.type === "complete") return { type: "complete" };
  if (value?.type !== "login") return undefined;
  const url = new URL(value.url);
  if (
    url.protocol !== "https:" &&
    !(url.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname))
  )
    throw new Error("Invalid sign-in address");
  return { type: "login", url: url.href, ...(typeof value.code === "string" ? { code: value.code } : {}) };
}
