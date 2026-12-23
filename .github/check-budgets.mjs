import { check } from '@onebudgetspec/sdk';
import { parseArgs } from 'node:util';
// `--save-results PATH` writes the whole report, whatever its verdicts, for CI's
// budget-results job to collect; `.github/budget-wiring.mjs` lists where it goes.
const {values}=parseArgs({options:{'save-results':{type:'string'}}});
const result=await check({paths:['.github/budgets.yaml'],saveResults:values['save-results']});
console.log(JSON.stringify(result.results.map(({id,actual,verdict,error})=>({id,actual,verdict,error})),null,2));
if(result.results.some(result=>result.verdict!=='within')) process.exitCode=1;
