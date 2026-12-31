import assert from 'node:assert/strict';
import { test } from 'node:test';

import { outgoingModel } from '#outgoingModel.ts';
import type { LlmModel, LlmProvider } from '#types.ts';

const providers: LlmProvider[] = [
	{ name: 'fixed', provider: 'openAI', params: { model: 'gpt-4o' } },
	{
		name: 'cel',
		provider: 'openAI',
		defaults: { transformation: { model: 'llmRequest.model.stripPrefix("a/")' } }
	},
	{ name: 'plain', provider: 'openAI' },
	{
		name: 'overridden',
		provider: 'openAI',
		params: { model: 'gpt-4o' },
		defaults: { overrides: { model: 'shared-forced' } }
	}
];

const referencing = (reference: string, extra: Partial<LlmModel> = {}): LlmModel => ({
	name: 'm',
	provider: { reference },
	...extra
});

test('an expression wins over a fixed name', () => {
	assert.deepEqual(
		outgoingModel(
			referencing('plain', { params: { model: 'own' }, transformation: { model: 'expr' } }),
			providers
		),
		{ kind: 'expression', value: 'expr' }
	);
	assert.deepEqual(outgoingModel(referencing('cel', { params: { model: 'own' } }), providers), {
		kind: 'expression',
		value: 'llmRequest.model.stripPrefix("a/")'
	});
});

test('prefers the model own value over its provider', () => {
	assert.deepEqual(outgoingModel(referencing('fixed', { params: { model: 'own' } }), providers), {
		kind: 'fixed',
		value: 'own'
	});
	assert.deepEqual(
		outgoingModel(referencing('cel', { transformation: { model: 'expr' } }), providers),
		{ kind: 'expression', value: 'expr' }
	);
});

test('inherits from the shared provider', () => {
	assert.deepEqual(outgoingModel(referencing('fixed'), providers), {
		kind: 'fixed',
		value: 'gpt-4o'
	});
	assert.deepEqual(outgoingModel(referencing('cel'), providers), {
		kind: 'expression',
		value: 'llmRequest.model.stripPrefix("a/")'
	});
});

test('an override wins over params.model but not over an expression', () => {
	assert.deepEqual(
		outgoingModel(
			referencing('fixed', { params: { model: 'own' }, overrides: { model: 'forced' } }),
			providers
		),
		{ kind: 'fixed', value: 'forced' }
	);
	assert.deepEqual(
		outgoingModel(referencing('overridden', { params: { model: 'own' } }), providers),
		{ kind: 'fixed', value: 'shared-forced' }
	);
	assert.deepEqual(
		outgoingModel(
			referencing('plain', { overrides: { model: 'forced' }, transformation: { model: 'expr' } }),
			providers
		),
		{ kind: 'expression', value: 'expr' }
	);
});

test('falls back to the requested model', () => {
	assert.equal(outgoingModel(referencing('plain'), providers), null);
	assert.equal(outgoingModel(referencing('missing'), providers), null);
	assert.equal(outgoingModel({ name: 'm', provider: 'openAI' }), null);
});
