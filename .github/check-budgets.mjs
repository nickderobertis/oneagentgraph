import { check } from '@onebudgetspec/sdk';
import { parseArgs } from 'node:util';
// `node check-budgets.mjs BUDGETS_FILE [--save-results PATH]`. The saved report is
// the whole report, whatever its verdicts, for CI's budget-results job to collect;
// `.github/budget-wiring.mjs` lists where it goes. Prints each budget's id, value,
// verdict and error as JSON on stdout. Exits 0 when every budget is within its
// limit, 1 when one is over or errored, and 2, with usage on stderr, for an invalid
// invocation.
const usage=detail=>{console.error(`${detail}\nusage: check-budgets.mjs BUDGETS_FILE [--save-results PATH]\nexit: 0 every budget within, 1 a budget over or errored, 2 invalid invocation`);process.exit(2);};
let parsed;
try {parsed=parseArgs({allowPositionals:true,options:{'save-results':{type:'string'}}});} catch(error) {usage(error.message);}
const {values,positionals}=parsed;
if(positionals.length!==1) usage(`expected one budgets file, got ${positionals.length}`);
const result=await check({paths:positionals,saveResults:values['save-results']});
console.log(JSON.stringify(result.results.map(({id,actual,verdict,error})=>({id,actual,verdict,error})),null,2));
if(result.results.some(result=>result.verdict!=='within')) process.exitCode=1;
