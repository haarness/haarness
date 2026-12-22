import type { Writable } from "node:stream";

/** Gives a program all of its standard input. One that ends before it has
 * read it (it could not start, it needs none) closes the pipe, and the write
 * then fails: its exit and what it printed say what happened, while an error
 * nobody listens for would stop the whole app behind an error box. */
export function giveInput(stdin: Writable, text: string) {
  stdin.on("error", () => {});
  stdin.end(text);
}
