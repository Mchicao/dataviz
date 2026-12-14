export function bundleFiles(manifest, roots) {
  const visited = new Set();
  const files = new Set();
  function visit(key) {
    if (visited.has(key)) {return;}
    const chunk = manifest[key];
    if (!chunk?.file) {throw new Error(`Build manifest has no chunk for ${key}`);}
    visited.add(key);
    files.add(chunk.file);
    for (const stylesheet of chunk.css ?? []) {files.add(stylesheet);}
    for (const dependency of chunk.imports ?? []) {visit(dependency);}
  }
  for (const root of roots) {visit(root);}
  return [...files].sort();
}
