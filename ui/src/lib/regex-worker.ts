/** Tries patterns against sample text off the main thread: a browser's regex engine can hang where the relay's can't. */
onmessage = (e: MessageEvent<{ patterns: string[]; text: string }>) => {
  postMessage(
    e.data.patterns.map((p) => {
      const source = p.replace(/^\(\?i\)/, "");
      for (const flags of ["iu", "i"]) {
        try {
          return new RegExp(source, flags).test(e.data.text);
        } catch {
          /* syntax only the relay's engine knows */
        }
      }
      return null;
    }),
  );
};
