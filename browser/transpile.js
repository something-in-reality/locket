// `node transpile.js <component> <name>` writes the component as the module `component/<name>.js`.

import { readFile } from "node:fs/promises";
import { transpileBytes, writeFiles } from "@bytecodealliance/jco-transpile";

const [component, name] = process.argv.slice(2);
const options = { name, outDir: "component", instantiation: "async", wasiShim: false, nodejsCompat: false };
const { files } = await transpileBytes(await readFile(component), options);
await writeFiles(files);
