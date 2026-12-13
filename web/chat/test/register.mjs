// node has no import maps: map the bare @noble/... imports to ../vendor like index.html does.
import { register } from 'node:module';
register('./loader.mjs', import.meta.url);
