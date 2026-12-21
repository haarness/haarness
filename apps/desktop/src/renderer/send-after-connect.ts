/**
 * A message sent before any model could answer it waits for the model a new
 * connection brings. The model is chosen a moment after the newest model list
 * is in, so the wait (`ms`) starts once `settled` (that list) has: a slow list
 * never drops the message on its own. Calls `forget` when the wait is over;
 * returns what cancels it.
 */
export function forgetAfterSettled(settled: () => Promise<unknown>, forget: () => void, ms = 3000): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let live = true;
  void settled()
    .catch(() => {})
    .then(() => {
      if (live) timer = setTimeout(forget, ms);
    });
  return () => {
    live = false;
    clearTimeout(timer);
  };
}
