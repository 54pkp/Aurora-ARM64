import { build } from 'esbuild';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';
const root = fileURLToPath(new URL('.',import.meta.url));
process.chdir(root);
await mkdir('dist',{recursive:true});
await build({
  absWorkingDir:root, entryPoints:['host.jsx'], bundle:true, format:'iife', platform:'browser', jsx:'automatic',
  loader:{'.css':'text'}, target:'safari17', legalComments:'none',
  define:{'process.env.NODE_ENV':'"production"'}, minify:true, outfile:'dist/host.js'
});
let notices=[];
for(const name of ['react','react-dom','scheduler']){
  const pkg=JSON.parse(await readFile('node_modules/'+name+'/package.json'));
  notices.push(name+' '+pkg.version+'\n'+await readFile('node_modules/'+name+'/LICENSE','utf8'));
}
await writeFile('dist/NOTICE',notices.join('\n'));
const js=await readFile('dist/host.js');
console.log(createHash('sha256').update(js).digest('hex'),js.length);
