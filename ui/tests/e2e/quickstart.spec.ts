import { expect, type Page, test } from '@playwright/test';

import { emptyConfig, json, mockGateway, mockXdsGateway } from '../fixtures';

const next = (page: Page) => page.getByRole('button', { name: /^(Next|Finish)$/ });
// Posted configs are checked field by field.
// biome-ignore lint/suspicious/noExplicitAny: test assertions on untyped config.
type Posted = Record<string, any>;

test('the LLM flow creates a mock model, chats, adds a key, and keeps its place', async ({
	page
}) => {
	const gateway = await mockGateway(page, emptyConfig());
	await page.goto('/quickstart');

	await page.getByRole('button', { name: 'Start Build an LLM gateway' }).click();
	await expect(page.getByRole('heading', { name: 'Connect a model' })).toBeVisible();
	await expect(next(page)).toBeDisabled();
	await page.getByRole('button', { name: 'Create all' }).click();
	await expect(page.locator('.qs-pill.ok')).toHaveCount(4);
	await expect(next(page)).toBeEnabled();
	const config = gateway.postedConfigs.at(-1) as Posted;
	expect(config.gateways['quickstart-mock']).toEqual({ port: 4100 });
	expect(config.routes[0]).toMatchObject({
		name: 'quickstart-mock-llm',
		gateways: 'quickstart-mock'
	});
	expect(config.llm.models).toContainEqual(
		expect.objectContaining({
			name: 'mock-chat',
			params: expect.objectContaining({ baseUrl: 'http://127.0.0.1:4100/v1' })
		})
	);

	await next(page).click();
	await expect(page).toHaveURL(/flow=llm&step=chat/);
	await page.getByRole('button', { name: 'Hello!' }).click();
	await expect(page.locator('.qs-message.assistant')).toHaveText('pong');
	expect(gateway.chatRequests.at(-1)).toMatchObject({ model: 'mock-chat' });

	// Reload keeps the step and the chat; a later step in the URL clamps to the furthest one.
	await page.reload();
	await expect(page.locator('.qs-message.assistant')).toHaveText('pong');
	await page.goto('/quickstart?flow=llm&step=logs');
	await expect(page).toHaveURL(/step=chat/);

	await next(page).click();
	await expect(page.getByRole('heading', { name: 'Require API keys' })).toBeVisible();
	await page.getByRole('button', { name: 'Create all' }).click();
	await expect(page.locator('.qs-pill.ok')).toHaveCount(2);
	const keys = (gateway.postedConfigs.at(-1) as Posted).llm.policies.apiKey;
	expect(keys.mode).toBe('strict');
	expect(keys.keys[0].key).toMatch(/^vk-qs-[0-9a-f]{12}$/);
	await page.getByRole('button', { name: 'Test the key' }).click();
	await expect(page.locator('.qs-checks li').first()).toHaveClass('ok');
	await next(page).click();

	await expect(page.getByRole('heading', { name: 'Connect a client' })).toBeVisible();
	await expect(page.getByText(`OPENAI_API_KEY=${keys.keys[0].key}`)).toBeVisible();
	await next(page).click();
	await expect(page.getByRole('heading', { name: 'See the traffic' })).toBeVisible();
	await expect(page.locator('.qs-table tbody tr')).toHaveCount(1);
	await next(page).click();

	await expect(page.getByRole('heading', { name: 'Here is what you created' })).toBeVisible();
	await expect(page.locator('.qs-summary-list .qs-pill', { hasText: 'Created' })).toHaveCount(5);
	await page.getByRole('button', { name: 'Remove quickstart resources' }).click();
	await page.getByRole('button', { name: 'Remove', exact: true }).click();
	await expect(page.locator('.qs-summary-list .qs-row')).toHaveCount(1);
	const removed = gateway.postedConfigs.at(-1) as Posted;
	expect(removed.gateways?.['quickstart-mock']).toBeUndefined();
	expect(removed.llm.models).toEqual([]);

	await page.getByRole('button', { name: 'Close Quickstart' }).click();
	await expect(page.getByRole('heading', { name: 'Gateway Overview' })).toBeVisible();
	await page.goto('/quickstart');
	await expect(page.getByRole('button', { name: 'Review Build an LLM gateway' })).toBeVisible();
});

test('the secure flow catches a request, requires a key, and hits the rate limit', async ({
	page
}) => {
	const gateway = await mockGateway(page, emptyConfig());
	let sinceLimit = 0;
	await page.route('**/v1/chat/completions', async route => {
		const body = route.request().postDataJSON() as { messages: Array<{ content: string }> };
		const prompt = body.messages.at(-1)?.content ?? '';
		const policies = (gateway.postedConfigs.at(-1) as Posted | undefined)?.llm?.policies;
		if (policies?.guardrails && /\d{3}-\d{2}-\d{4}/.test(prompt)) {
			await route.fulfill({ status: 403, body: 'The request was rejected' });
			return;
		}
		if (Array.isArray(policies?.localRateLimit) && ++sinceLimit > 3) {
			await route.fulfill({ status: 429, body: 'rate limit exceeded' });
			return;
		}
		const content = policies?.guardrails ? prompt.replace(/\S+@\S+/, '<EMAIL_ADDRESS>') : prompt;
		await json(route, { choices: [{ message: { role: 'assistant', content } }] });
	});
	await page.goto('/quickstart?flow=secure');

	await page.getByRole('button', { name: 'Create all' }).click();
	await next(page).click();

	await expect(page.getByRole('heading', { name: 'Add guardrails' })).toBeVisible();
	await page.getByRole('button', { name: 'Create Guardrails' }).click();
	await expect(page.locator('.qs-pill.ok')).toHaveText('Created');
	await page.getByRole('button', { name: 'My SSN is 123-45-6789' }).click();
	await expect(page.getByText('Rejected by guardrails')).toBeVisible();
	await page.getByRole('button', { name: 'Email me at ada@test.dev' }).click();
	await expect(page.getByText('Masked by guardrails')).toBeVisible();
	await next(page).click();

	await page.getByRole('button', { name: 'Create all' }).click();
	await expect(page.locator('.qs-pill.ok')).toHaveCount(2);
	await page.getByRole('button', { name: 'Hello!' }).click();
	await expect(next(page)).toBeEnabled();
	await next(page).click();

	await expect(page.getByRole('heading', { name: 'Limit requests' })).toBeVisible();
	await page.getByRole('button', { name: 'Create Local rate limit' }).click();
	await expect(page.locator('.qs-pill.ok')).toHaveText('Created');
	await expect(next(page)).toBeDisabled();
	await page.getByRole('button', { name: 'Send 5 requests' }).click();
	await expect(page.locator('.qs-burst .qs-tag')).toHaveText(['200', '200', '200', '429', '429']);
	await next(page).click();
	await expect(page.getByRole('heading', { name: 'Here is what you created' })).toBeVisible();
});

test('the MCP flow adds demo tools, guards them, and calls one', async ({ page }) => {
	const gateway = await mockGateway(page, emptyConfig());
	await page.goto('/quickstart?flow=mcp');

	await expect(page.getByRole('heading', { name: 'Connect an MCP server' })).toBeVisible();
	await page.getByRole('button', { name: 'Create all' }).click();
	await expect(page.locator('.qs-tools code')).toHaveText(['echo']);
	const target = (gateway.postedConfigs.at(-1) as Posted).mcp.targets[0];
	expect(target).toMatchObject({ name: 'quickstart-tools', openapi: { host: '127.0.0.1:4100' } });
	expect(JSON.parse(target.openapi.schema).paths['/tools/echo'].post.operationId).toBe('echo');
	await next(page).click();

	await page.getByRole('button', { name: 'Create MCP authorization' }).click();
	await expect(page.locator('.qs-pill.ok')).toHaveText('Created');
	expect((gateway.postedConfigs.at(-1) as Posted).mcp.policies.mcpAuthorization).toEqual({
		rules: ['mcp.tool.name != "delete_note"']
	});
	await next(page).click();

	await expect(page.getByRole('heading', { name: 'Call a tool' })).toBeVisible();
	await page.getByRole('button', { name: 'Run' }).click();
	await expect(page.getByRole('heading', { name: 'Result' })).toBeVisible();
	expect(gateway.mcpRequests.at(-1)).toMatchObject({
		method: 'tools/call',
		params: { name: 'echo', arguments: { text: '' } }
	});
	await next(page).click();
	await expect(page.getByRole('heading', { name: 'Here is what you created' })).toBeVisible();
});

test('a preset edited elsewhere shows as edited and resets to the preset', async ({ page }) => {
	const gateway = await mockGateway(page, emptyConfig());
	await page.goto('/quickstart?flow=secure');
	await page.getByRole('button', { name: 'Create all' }).click();
	await next(page).click();
	await page.getByRole('button', { name: 'Create Guardrails' }).click();
	await expect(page.locator('.qs-pill.ok')).toHaveText('Created');

	await page.getByRole('button', { name: 'Edit Guardrails' }).click();
	const editor = page.getByRole('textbox', { name: 'Configuration YAML' });
	await editor.fill('request: []\nresponse: []\n');
	await page.getByRole('button', { name: 'Save' }).click();
	await expect(page.locator('.qs-pill.ok')).toContainText('Edited');

	await page.getByRole('button', { name: 'Reset Guardrails to preset' }).click();
	await page.getByRole('button', { name: 'Reset', exact: true }).click();
	await expect(page.locator('.qs-pill.ok')).toHaveText('Created');
	expect((gateway.postedConfigs.at(-1) as Posted).llm.policies.guardrails.request).toHaveLength(2);
});

test('the welcome replaces the first-run modal and leads into a flow', async ({ page }) => {
	await mockGateway(page, {});
	await page.goto('/');
	await expect(page.getByRole('heading', { name: 'Welcome to agentgateway!' })).toBeVisible();
	await page.getByRole('link', { name: /MCP gateway/ }).click();
	await expect(page).toHaveURL(/\/quickstart\?flow=mcp&step=server/);
	await expect(page.getByRole('heading', { name: 'Connect an MCP server' })).toBeVisible();
});

test('the quickstart is view only in config dump mode', async ({ page }) => {
	await mockXdsGateway(page);
	await page.goto('/quickstart?flow=llm');
	await expect(page.getByText('View only')).toBeVisible();
	await expect(page.getByText('Not available').first()).toBeVisible();
	await expect(next(page)).toBeEnabled();
});
