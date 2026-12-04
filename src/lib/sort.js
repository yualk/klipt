// Order the library upstream of its render window without mutating the input.

// Reuse numeric collation for name sorts and ties; numeric-only sorts don't need it.
/** @type {Intl.Collator["compare"] | undefined} */
let compareNames;

/**
 * @typedef {import('$lib/types').ClipEntry} ClipEntry
 */

/**
 * Return a new array of `clips` ordered by `key` ('date' | 'name' | 'size') in
 * `dir` ('asc' | 'desc'). Date sorts on mtime, size on bytes, name with a
 * numeric-aware locale compare (so clip2 precedes clip10). Unknown keys fall
 * back to date. The input array is never mutated.
 * @param {ClipEntry[]} clips
 * @param {string} key
 * @param {string} dir
 * @returns {ClipEntry[]}
 */
export function sortClips(clips, key, dir) {
  const mul = dir === "asc" ? 1 : -1;
  return clips.slice().sort((a, b) => {
    let r = 0;
    if (key === "size") r = a.size_bytes - b.size_bytes;
    else if (key !== "name") r = a.modified - b.modified;
    if (r === 0) {
      compareNames ??= new Intl.Collator(undefined, { numeric: true, sensitivity: "base" }).compare;
      r = compareNames(a.name, b.name);
    }
    return r * mul;
  });
}
