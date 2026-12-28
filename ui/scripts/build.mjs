import { fork } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { availableParallelism } from 'node:os';

// Include generated files so deleting or editing one also forces regeneration.
function schemaFingerprint() {
	const hash = createHash('sha256');
	for (const file of [
		'scripts/generate-schema.mjs',
		'pnpm-lock.yaml',
		'../schema/admin.json',
		'../schema/cel.json',
		'../schema/config.json',
		'src/cel.d.ts',
		'src/gateway-admin.d.ts',
		'src/gateway-config.d.ts',
		'src/generated/cel-schema.json',
		'src/generated/schema.json'
	]) {
		if (!existsSync(file)) return null;
		hash.update(createHash('sha256').update(readFileSync(file)).digest());
	}
	return hash.digest('hex');
}

const stamp = 'node_modules/.tmp/schema.sha256';
// The generator also removes obsolete schema copies from the public assets.
const staleAssets = ['admin', 'cel', 'config'].some(name =>
	existsSync(`public/${name}-schema.json`)
);
if (staleAssets || !existsSync(stamp) || readFileSync(stamp, 'utf8') !== schemaFingerprint()) {
	await import('./generate-schema.mjs');
	mkdirSync('node_modules/.tmp', { recursive: true });
	writeFileSync(stamp, schemaFingerprint());
}

// Larger thread pools contend heavily on high-core-count build hosts.
const threads = String(Math.min(8, availableParallelism()));
process.env.ROLLDOWN_WORKER_THREADS ??= threads;
process.env.RAYON_NUM_THREADS ??= threads;

// Both tools consume the generated schemas. Neither needs the other's output.
for (const child of [
	fork('node_modules/typescript/bin/tsc', ['-b']),
	fork('node_modules/vite/bin/vite.js', ['build', ...process.argv.slice(2)])
]) {
	child.on('exit', code => {
		if (code !== 0) process.exitCode = code ?? 1;
	});
}
