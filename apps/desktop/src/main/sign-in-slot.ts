/**
 * The one sign-in Desktop runs at a time. Starting one takes a moment (the
 * command's path is looked up first), and a cancel in that moment also counts:
 * the command is then never started, so no sign-in is left waiting unseen.
 */
export function signInSlot<Command extends { kill(): unknown }>() {
  let open: Command | undefined;
  let turn = 0;
  return {
    /** Starts a sign-in's turn. Throws while another sign-in is open. */
    begin(): number {
      if (open) throw new Error("Sign-in is already open in your browser.");
      return ++turn;
    },
    /** Whether the turn is still the newest, not cancelled or overtaken. */
    live(begun: number): boolean {
      return begun === turn;
    },
    /** The command of the newest turn has started. */
    hold(command: Command) {
      open = command;
    },
    /** The command has signed in or ended; a cancel no longer stops it. */
    release(command: Command) {
      if (open === command) open = undefined;
    },
    /** Stops the open sign-in, or the one still starting. */
    cancel() {
      turn++;
      open?.kill();
      open = undefined;
    },
  };
}
