import { check } from '@onebudgetspec/sdk';
import { parseArgs } from 'node:util';
// `node check-budgets.mjs BUDGETS_FILE [--save-results PATH]`. The saved report is
// the whole report, whatever its verdicts, for CI's budget-results job to collect;
// `.github/budget-wiring.mjs` lists where it goes.
const {values,positionals}=parseArgs({allowPositionals:true,options:{'save-results':{type:'string'}}});
if(positionals.length!==1) {console.error('usage: check-budgets.mjs BUDGETS_FILE [--save-results PATH]');process.exit(2);}
const result=await check({paths:positionals,saveResults:values['save-results']});
console.log(JSON.stringify(result.results.map(({id,actual,verdict,error})=>({id,actual,verdict,error})),null,2));
if(result.results.some(result=>result.verdict!=='within')) process.exitCode=1;
