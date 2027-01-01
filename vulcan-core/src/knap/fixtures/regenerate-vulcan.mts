// Recomputes the `expected` field of every case in vulcan.json with upstream
// Knap, so the Vulcan-own cases stay answers from the reference
// implementation rather than from Vulcan. Run from a checkout of
// github.com/obsidianmd/knap at the pinned commit (fixtures/PROVENANCE.md),
// with its dependencies installed:
//
//   npx tsx regenerate-vulcan.mts <knap-checkout> vulcan.json > vulcan.json.new
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

const [checkout, file] = process.argv.slice(2);
const { createEngine, standardFilters } = await import(resolve(checkout, 'src/index.ts'));
const engine = createEngine({ filters: standardFilters });
const corpus = JSON.parse(readFileSync(file, 'utf8'));
for (const testCase of corpus.cases) {
	// Node rereads TZ when it changes, so each case renders in its zone.
	process.env.TZ = testCase.time_zone ?? 'UTC';
	const result = await engine.render(testCase.template, { variables: structuredClone(testCase.variables) });
	testCase.expected = {
		output: result.output,
		errors: result.errors.map(error => error.code),
		warnings: result.warnings.map(warning => ({ code: warning.code, filter: warning.filter })),
	};
}
process.stdout.write(JSON.stringify(corpus, null, '\t') + '\n');
