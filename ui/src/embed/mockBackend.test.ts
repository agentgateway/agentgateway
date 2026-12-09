import assert from 'node:assert/strict';
import { test } from 'node:test';

import {
	applyGuardrails,
	createMockBackend,
	takeRateLimit,
	toolAllowed
} from '#embed/mockBackend.ts';

function backend() {
	let clock = Date.parse('2026-01-01T00:00:00Z');
	const mock = createMockBackend(undefined, undefined, () => clock);
	const call = async (
		path: string,
		method = 'GET',
		body?: unknown,
		headers?: Record<string, string>
	) => {
		const response = await mock.handle(path, {
			method,
			headers,
			body: body === undefined ? undefined : JSON.stringify(body)
		});
		const text = await response.text();
		let json: unknown;
		try {
			json = JSON.parse(text);
		} catch {}
		// biome-ignore lint/suspicious/noExplicitAny: tests read arbitrary JSON responses.
		return { status: response.status, text, json: json as Record<string, any> };
	};
	const chat = (content: string, apiKey?: string) =>
		call(
			'http://localhost:4000/v1/chat/completions',
			'POST',
			{ model: 'mock-chat', messages: [{ role: 'user', content }] },
			apiKey ? { Authorization: `Bearer ${apiKey}` } : undefined
		);
	const put = (kind: string, value: unknown, id?: string) =>
		call(`/api/config/resources/${kind}${id ? `/${id}` : ''}`, 'PUT', { value });
	return { mock, call, chat, put, tick: (ms: number) => (clock += ms) };
}

test('resource CRUD upserts, lists and deletes by kind', async () => {
	const { call, put } = backend();
	await put('llm.model', { name: 'mock-chat', provider: 'openAI', params: { model: 'mock-chat' } });
	await put('llm.model', { name: 'mock-chat', provider: 'openAI', params: { model: 'v2' } });
	await put('traffic.gateway', { name: 'quickstart-mock', port: 4100 });
	await put('llm.policy', [{ type: 'requests', maxTokens: 3 }], 'localRateLimit');

	const models = await call('/api/config/resources/llm.model');
	assert.deepEqual(
		models.json.resources.map((r: { id: string; value: { params: { model: string } } }) => [
			r.id,
			r.value.params.model
		]),
		[['mock-chat', 'v2']]
	);
	const config = (await call('/api/config')).json;
	assert.deepEqual(config.gateways, { 'quickstart-mock': { port: 4100 } });
	assert.ok(Array.isArray(config.llm.policies.localRateLimit));
	const runtime = (await call('/api/runtime')).json;
	assert.equal(runtime.config.llm, true);
	assert.equal(runtime.ui.configStoreMode, 'file');

	await call('/api/config/resources/llm.model/mock-chat', 'DELETE');
	assert.equal((await call('/api/config/resources/llm.model')).json.resources.length, 0);
	assert.equal((await call('/api/unknown')).status, 501);
});

test('a key with only metadata is generated and returned once', async () => {
	const { put, call } = backend();
	await put('llm.policy', { mode: 'strict' }, 'apiKey');
	const saved = (await put('llm.apiKey', { metadata: { name: 'alice' } })).json.resources[0];
	assert.match(saved.value.key, /^agw_sk_/);
	assert.ok('keyHash' in saved.value);
	const keys = (await call('/api/config/resources/llm.apiKey')).json.resources;
	assert.equal(keys[0].id, saved.id);
	// Rewriting the policy keeps its keys.
	await put('llm.policy', { mode: 'optional' }, 'apiKey');
	assert.equal((await call('/api/config/resources/llm.apiKey')).json.resources.length, 1);
});

test('chat applies API keys, rate limits and guardrails, and logs every request', async () => {
	const { put, chat, call, tick } = backend();
	assert.equal((await chat('hi')).status, 404);
	await put('llm.model', { name: 'mock-chat', provider: 'openAI', params: { model: 'mock-chat' } });

	const ok = await chat('Hello!');
	assert.equal(ok.status, 200);
	assert.equal(ok.json.choices[0].message.content, 'Mock reply. You said: Hello!');
	assert.deepEqual(ok.json.usage, { prompt_tokens: 12, completion_tokens: 9, total_tokens: 21 });

	await put(
		'llm.policy',
		{
			request: [
				{ regex: { action: 'reject', rules: [{ builtin: 'ssn' }, { builtin: 'creditCard' }] } },
				{ regex: { action: 'mask', rules: [{ builtin: 'email' }, { builtin: 'phoneNumber' }] } }
			],
			response: []
		},
		'guardrails'
	);
	assert.equal((await chat('My SSN is 123-45-6789')).status, 403);
	const masked = await chat('Email me at ada@test.dev');
	assert.equal(
		masked.json.choices[0].message.content,
		'Mock reply. You said: Email me at <EMAIL_ADDRESS>'
	);

	await put('llm.policy', { mode: 'strict' }, 'apiKey');
	await put('llm.apiKey', { key: 'vk-qs-abc', metadata: { name: 'alice', user: 'alice' } });
	assert.equal((await chat('hi')).status, 401);
	assert.equal((await chat('hi', 'wrong')).status, 401);
	assert.equal((await chat('hi', 'vk-qs-abc')).status, 200);

	await put(
		'llm.policy',
		[{ type: 'requests', maxTokens: 3, tokensPerFill: 3, fillInterval: '60s' }],
		'localRateLimit'
	);
	const statuses = [];
	for (let i = 0; i < 5; i++) statuses.push((await chat('hi', 'vk-qs-abc')).status);
	assert.deepEqual(statuses, [200, 200, 200, 429, 429]);
	tick(60_000);
	assert.equal((await chat('hi', 'vk-qs-abc')).status, 200);

	const logs = (await call('/api/logs/search', 'POST', { limit: 5 })).json;
	assert.equal(logs.logs.length, 5);
	assert.equal(logs.logs[0].httpStatus, 200);
	assert.equal(logs.logs[0].genAi.requestModel, 'mock-chat');
	assert.equal(logs.logs[0].genAi.providerName, 'openai');
	assert.ok(logs.nextCursor);
	const total = (await call('/api/logs/analytics/summary', 'POST', {})).json.groups[0];
	assert.equal(total.requests, 13);
	assert.equal(total.totalTokens, 21 * 7);
	assert.equal(total.errors, 6);
});

test('MCP lists and calls demo tools filtered by the authorization rule', async () => {
	const { put, call } = backend();
	const rpc = (method: string, params?: unknown) =>
		call('http://localhost:3000/mcp', 'POST', { jsonrpc: '2.0', id: 1, method, params });
	assert.equal((await rpc('tools/list')).status, 404);
	await put('mcp.target', { name: 'quickstart-tools', openapi: { host: '127.0.0.1:4100' } });
	const names = async () =>
		(await rpc('tools/list')).json.result.tools.map((tool: { name: string }) => tool.name);
	assert.deepEqual(await names(), ['get_time', 'echo', 'delete_note']);

	await put('mcp.policy', { rules: ['mcp.tool.name != "delete_note"'] }, 'mcpAuthorization');
	assert.deepEqual(await names(), ['get_time', 'echo']);
	const echo = await rpc('tools/call', { name: 'echo', arguments: { message: 'Hello' } });
	assert.deepEqual(echo.json.result.structuredContent, { message: 'Hello' });
	assert.ok((await rpc('tools/call', { name: 'delete_note', arguments: { id: '1' } })).json.error);
	const logs = (await call('/api/logs/search', 'POST', {})).json.logs;
	assert.deepEqual(
		logs.map((log: { httpStatus: number }) => log.httpStatus),
		[403, 200]
	);
});

test('policy helpers', () => {
	assert.equal(toolAllowed(undefined, 'x'), true);
	assert.equal(toolAllowed(['true'], 'x'), true);
	assert.equal(toolAllowed(['mcp.tool.name == "echo"'], 'echo'), true);
	assert.equal(toolAllowed(['mcp.tool.name == "echo"'], 'get_time'), false);
	assert.equal(toolAllowed(['something else'], 'echo'), false);

	const masked = applyGuardrails(
		{
			request: [
				{ regex: { action: 'mask', rules: [{ builtin: 'phoneNumber' }, { pattern: 'secret' }] } }
			]
		},
		[{ role: 'user', content: 'call 555-123-4567 about secret' }]
	);
	assert.equal(masked.messages[0].content, 'call <PHONE_NUMBER> about <masked>');
	const rejected = applyGuardrails(
		{
			request: [
				{
					regex: { action: 'reject', rules: [{ builtin: 'creditCard' }] },
					rejection: { status: 400, body: 'no' }
				}
			]
		},
		[{ role: 'user', content: 'card 4111 1111 1111 1111' }]
	);
	assert.deepEqual(rejected.rejected, { status: 400, body: 'no' });

	const state = { config: {}, rawConfig: null, logs: [], buckets: {} };
	const limit = [{ type: 'requests', maxTokens: 1, tokensPerFill: 1, fillInterval: '1s' }];
	assert.equal(takeRateLimit(state, limit, 0), true);
	assert.equal(takeRateLimit(state, limit, 500), false);
	assert.equal(takeRateLimit(state, limit, 1000), true);
});
