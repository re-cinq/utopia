/** Task 18: the light label normalization used by the proposal same-name check. It only merges "spelled differently but word for word the same":
 *  whitespace removed, full-width brackets made half-width. It deliberately does no semantic closeness ("porosity" vs "pore fraction"); that is the job of the phrase alignment's
 *  vector merge, and this only stops duplicates that are the same word for word. */
export function normalizeLabel(s: string): string {
  return s.replace(/\s+/g, "").replace(/（/g, "(").replace(/）/g, ")");
}
