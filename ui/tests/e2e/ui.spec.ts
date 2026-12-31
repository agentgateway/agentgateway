import { expect, type Page, type Request, test } from '@playwright/test';

import {
	configWithClaudeSubscriptionKey,
	emptyConfig,
	fileResources,
	mockGateway,
	mockXdsGateway,
	populatedConfig,
	runtimeEndpoints,
	sameOriginGatewayConfig,
	xdsDump,
	xdsDumpModels,
	xdsWildcardModel
} from '../fixtures';

const pages = [
	['/', 'Gateway Overview'],
	['/llm/models', 'LLM Models'],
	['/llm/policies', 'LLM Policies'],
	['/llm/guardrails', 'LLM Guardrails'],
	['/llm/logs', 'Logs'],
	['/llm/analytics', 'Analytics'],
	['/access/api-keys', 'API Keys'],
	['/llm/playground', 'LLM Playground'],
	['/access/client-setup', 'Client Setup'],
	['/mcp/servers', 'MCP Servers'],
	['/mcp/policies', 'MCP Policies'],
	['/mcp/playground', 'MCP Playground'],
	['/traffic/gateways', 'Traffic Gateways'],
	['/traffic/listeners', 'Traffic Listeners'],
	['/traffic/routes', 'Traffic Routes'],
	['/cel', 'CEL Playground'],
	['/access/authentication', 'Authentication'],
	['/settings', 'UI']
] as const;

test('core pages render with mocked gateway data', async ({ page }) => {
	await mockGateway(page);
	await page.goto('/');

	for (const [path, heading] of pages) {
		if (path !== '/') {
			await page.locator(`.nav-list a[href="${path}"]`).click();
		}
		await expect(page.getByRole('heading', { name: heading, exact: true })).toBeVisible();
		await expect(page.locator('body')).not.toContainText('Configuration API unavailable');
	}
});

test('log table fits narrow windows without scrolling sideways', async ({ page }) => {
	await page.setViewportSize({ width: 1100, height: 800 });
	await mockGateway(page);
	await page.goto('/llm/logs');

	await expect(page.locator('.log-call-preview')).toHaveText('Summarize the result.');
	const content = page.locator('.log-table .ant-table-content');
	expect(await content.evaluate(element => element.scrollWidth - element.clientWidth)).toBe(0);
});

test('log detail renders the normalized conversation', async ({ page }) => {
	// The Turn column only shows on wide windows.
	await page.setViewportSize({ width: 1700, height: 900 });
	await mockGateway(page);
	await page.goto('/llm/logs?log=log-1#conversation-step-3');

	await expect(page.locator('.log-call-preview')).toHaveText('Summarize the result.');
	const turn = page.getByLabel('Tool result → Assistant');
	await expect(turn).toBeVisible();
	await turn.hover();
	await expect(page.getByRole('tooltip')).toHaveText('Tool result → Assistant');
	await expect(page.getByRole('heading', { name: 'Trajectory' })).toBeVisible();
	await expect(page.locator('.log-conversation')).toHaveAttribute('open', '');
	await expect(page.locator('#conversation-step-3')).toBeVisible();
	await expect(page.locator('.log-trajectory-bar.input')).toHaveCount(2);
	await expect(page.locator('.log-trajectory-bar.input.system')).toHaveCount(1);
	await expect(page.locator('.log-trajectory-bar.model')).toHaveCount(2);
	await expect(page.locator('.log-trajectory-bar.tool-call')).toHaveCount(1);
	await expect(page.locator('.log-trajectory-bar.tool-result')).toHaveCount(1);
	await expect(page.locator('.log-markdown strong')).toHaveText('pong');
	await expect(page.locator('.log-markdown a, .log-markdown img')).toHaveCount(0);
	await expect(page.locator('.log-msg.system .log-markdown')).toContainText('docs [image: probe]');
	const systemMarkdown = page.locator('.log-msg.system .log-markdown');
	await expect(systemMarkdown).toContainText('<img src="x" onerror=');
	await expect(systemMarkdown).toContainText('raw-html-probe<script>');
	await expect(systemMarkdown.locator('img, script, [onerror], [src]')).toHaveCount(0);
	expect(await page.evaluate(() => '__logMarkdownProbe' in window)).toBe(false);
	await expect(systemMarkdown).toHaveClass(/collapsed/);
	const systemHeading = await systemMarkdown.locator('h1').elementHandle();
	await page.locator('.log-msg.system .log-msg-toggle').click();
	await expect(systemMarkdown).not.toHaveClass(/collapsed/);
	await expect(systemMarkdown.locator('h1')).toHaveCount(1);
	expect(await systemHeading?.evaluate(node => node.isConnected)).toBe(true);
	await expect(page.locator('.log-tool-block.call')).toHaveCount(1);
	await expect(page.locator('.log-tool-block.result')).toHaveCount(1);
	await expect(page.locator('.log-tool-block.reasoning')).toHaveCount(2);
	await expect(page.locator('.log-tool-block.reasoning').nth(0)).toContainText(
		'Checking the source'
	);
	await expect(page.locator('.log-tool-block.reasoning').nth(1)).toContainText(
		'Encrypted (4 bytes)'
	);

	await page.locator('.log-tool-block.call .log-tool-toggle').click();
	await expect(page.locator('.log-tool-block.call .log-tool-text')).toHaveText(
		'line one\nline two'
	);
	await page.locator('.log-tool-block.result .log-tool-toggle').click();
	await expect(page.locator('.log-tool-block.result .json-block')).toContainText('"answer": "ok"');

	await page.getByRole('button', { name: 'Step 4: Tool call: lookup' }).click();
	await expect(page.locator('.log-trajectory-caption > span')).toHaveText(
		'Step 4 Tool call: lookup'
	);
	await page.getByRole('link', { name: 'Jump to conversation' }).click();
	await expect(page).toHaveURL(/#conversation-step-4$/);
	await expect(page.locator('#conversation-step-4')).toBeInViewport();
});

test('log settings migrate prompt logging to the database LLM mode', async ({ page }) => {
	const config = populatedConfig();
	config.frontendPolicies = {
		accessLog: {
			add: {
				'gen_ai.prompt': 'llm.prompt',
				'gen_ai.completion': 'llm.completion.map(c, {"role":"assistant", "content": c})',
				trace: 'request.id'
			},
			database: {
				add: {
					'gen_ai.prompt': 'llm.prompt',
					'gen_ai.completion': 'llm.completion.map(c, {"role":"assistant", "content": c})',
					tenant: 'jwt.sub'
				}
			}
		}
	};
	const gateway = await mockGateway(page, config);

	await page.goto('/llm/logs');
	const settings = page.getByRole('button', { name: 'Settings', exact: true });
	await settings.click();
	const fullLogging = page.getByRole('checkbox', {
		name: /Include prompts and completions in logs/
	});
	await expect(fullLogging).toBeChecked();

	await fullLogging.uncheck();
	await page.getByRole('button', { name: 'Save settings' }).click();
	await expect(fullLogging).toBeHidden();
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	expect(gateway.postedConfigs[0].frontendPolicies).toEqual({
		accessLog: {
			add: {
				'gen_ai.prompt': 'llm.prompt',
				'gen_ai.completion': 'llm.completion.map(c, {"role":"assistant", "content": c})',
				trace: 'request.id'
			},
			database: {
				llm: 'metadata',
				add: { tenant: 'jwt.sub' }
			}
		}
	});

	await settings.click();
	await fullLogging.check();
	await page.getByRole('button', { name: 'Save settings' }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(2);
	expect(gateway.postedConfigs[1].frontendPolicies).toEqual({
		accessLog: {
			add: {
				'gen_ai.prompt': 'llm.prompt',
				'gen_ai.completion': 'llm.completion.map(c, {"role":"assistant", "content": c})',
				trace: 'request.id'
			},
			database: {
				llm: 'full',
				add: { tenant: 'jwt.sub' }
			}
		}
	});
});

test('onboards all surfaces from a completely empty config', async ({ page }) => {
	const gateway = await mockGateway(page, {});
	await page.goto('/');

	await expect(page.getByRole('heading', { name: 'Welcome to Agentgateway' })).toBeVisible();
	await expect(page.getByRole('button', { name: /LLM/ })).toBeVisible();
	await expect(page.getByRole('button', { name: /MCP/ })).toBeVisible();
	await page.getByRole('button', { name: /^Enable Traffic/ }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	expect(gateway.postedConfigs[0].gateways).toMatchObject({
		public: { port: 8080 }
	});
	await expect(page.getByRole('heading', { name: 'Welcome to Agentgateway' })).toBeVisible();
	await expect(page.locator('.nav-list').getByRole('link', { name: 'Gateways' })).toBeVisible();

	await page.getByRole('button', { name: /LLM/ }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(2);
	expect(gateway.postedConfigs[1].llm).toEqual({
		gateways: 'public'
	});
	await expect(page.getByRole('heading', { name: 'Welcome to Agentgateway' })).toBeVisible();

	await page.getByRole('button', { name: /MCP/ }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(3);
	expect(gateway.postedConfigs[2].mcp).toEqual({
		gateways: 'public'
	});
	await expect(page.getByRole('heading', { name: 'Welcome to Agentgateway' })).toBeVisible();
	await page.getByRole('button', { name: 'Continue' }).click();
	await expect(page.getByRole('heading', { name: 'Gateway Overview' })).toBeVisible();
});

test('enforces default gateway constraints', async ({ page }) => {
	const gateway = await mockGateway(page, {
		gateways: { public: { port: 8080 } },
		llm: { models: [], providers: [], virtualModels: [] },
		mcp: { targets: [] },
		ui: {}
	});
	await page.goto('/traffic/gateways');
	await page.getByRole('button', { name: 'Add gateway' }).click();

	const defaultGateway = page.getByRole('checkbox', {
		name: /Default gateway/
	});
	const name = page.getByRole('textbox', { name: /^Name/ });
	await defaultGateway.check();
	await expect(name).toHaveValue('default');
	await expect(name).toBeDisabled();
	await expect(page.getByText(/impact LLM, UI, MCP traffic/)).toBeVisible();

	await defaultGateway.uncheck();
	await expect(name).toHaveValue('public-2');
	await name.fill('default');
	await expect(page.getByText('Default name is reserved')).toBeVisible();
	await expect(page.getByRole('button', { name: 'Save gateway' })).toBeDisabled();

	await defaultGateway.check();
	await page.getByRole('button', { name: 'Save gateway' }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);

	await page.getByRole('button', { name: 'Add gateway' }).click();

	await expect(page.getByRole('checkbox', { name: /Default gateway/ })).toBeDisabled();
	await expect(page.getByText('Another gateway is already the default gateway.')).toBeVisible();
});

test('hybrid settings shows file diff without applying it', async ({ page }) => {
	const gateway = await mockGateway(page, {
		gateways: { public: { port: 8080 } }
	});
	gateway.useHybridStore();
	await page.goto('/settings/ui');

	await page.getByRole('combobox', { name: 'Public UI gateway' }).click();
	await page.getByRole('option', { name: /public/ }).click();
	const apply = page.getByRole('button', { name: 'Save UI gateway' });
	await expect(apply).toBeDisabled();

	await page.getByRole('button', { name: 'View diff' }).click();
	const diff = page.locator('.drawer.nested');
	await expect(diff).toBeVisible();
	const save = diff.getByRole('button', { name: 'Save' });
	await expect(save).toBeDisabled();
	await expect(save).toBeInViewport();
	await save.hover({ force: true });
	await expect(page.getByRole('tooltip').getByText(/read-only in hybrid mode/)).toBeVisible();
	expect(gateway.postedConfigs).toHaveLength(0);

	await page.keyboard.down('ControlOrMeta');
	await page.keyboard.down('Shift');
	await expect(page.getByRole('tooltip').getByText(/Override active/)).toBeVisible();
	await save.click({ force: true });
	await page.keyboard.up('Shift');
	await page.keyboard.up('ControlOrMeta');
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	await expect(diff).not.toBeVisible();
});

test('raw configuration lists hybrid database resources with masked keys', async ({ page }) => {
	const gateway = await mockGateway(page, {});
	gateway.useHybridStore();
	await page.route('**/api/config/resources', route =>
		route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				resources: [
					{
						kind: 'llm.model',
						id: 'model-id',
						value: { id: 'model-id', name: 'test-model' },
						source: 'database',
						revision: 2,
						createdAt: '2026-07-10T00:00:00Z',
						updatedAt: '2026-07-10T01:00:00Z'
					},
					{
						kind: 'llm.apiKey',
						id: 'key-id',
						value: {
							key: 'agw_sk_supersecret123',
							metadata: {
								'agentgateway.dev/id': 'key-id',
								'agentgateway.dev/createdAt': 1783641600,
								name: 'Test key'
							}
						},
						source: 'database',
						revision: 1,
						createdAt: '2026-07-10T00:00:00Z',
						updatedAt: '2026-07-10T01:00:00Z'
					}
				]
			})
		})
	);
	await page.goto('/raw-config');
	await page.getByRole('tab', { name: 'Database' }).click();

	await expect(page.getByRole('cell', { name: 'llm.model' })).toBeVisible();
	await expect(page.getByRole('cell', { name: 'llm.apiKey' })).toBeVisible();
	await page
		.getByRole('row', { name: /llm.apiKey/ })
		.getByText('View JSON')
		.click();
	await expect(page.getByText('agw_sk_...t123')).toBeVisible();
	await expect(page.locator('body')).not.toContainText('agw_sk_supersecret123');
});

test('onboards LLM and MCP onto the UI gateway when present', async ({ page }) => {
	const gateway = await mockGateway(page, {
		config: {},
		gateways: {
			default: {
				port: 4000
			}
		},
		ui: {
			gateways: 'default'
		}
	});
	await page.goto('/');

	await expect(page.getByRole('heading', { name: 'Welcome to Agentgateway' })).toBeVisible();
	await expect(page.getByRole('button', { name: /^Traffic enabled/ })).toBeDisabled();

	await page.getByRole('button', { name: /LLM/ }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	expect(gateway.postedConfigs[0].llm).toMatchObject({
		gateways: 'default'
	});
	expect(gateway.postedConfigs[0].llm).not.toHaveProperty('port');

	await page.getByRole('button', { name: /MCP/ }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(2);
	expect(gateway.postedConfigs[1].mcp).toMatchObject({
		gateways: 'default'
	});
	expect(gateway.postedConfigs[1].mcp).not.toHaveProperty('port');

	await expect(page.getByRole('button', { name: /^Traffic enabled/ })).toBeVisible();
	await expect(page.locator('.nav-list').getByRole('link', { name: 'Gateways' })).toBeVisible();
});

for (const delayed of ['first', 'second']) {
	test(`shows the welcome screen when the ${delayed} runtime request resolves last`, async ({
		page
	}) => {
		await mockGateway(page, {
			config: {},
			gateways: {
				default: {
					port: 4000
				}
			},
			ui: {
				gateways: 'default'
			}
		});
		let runtimeRequests = 0;
		let held: Request | undefined;
		let otherFinished = () => {};
		const otherResponse = new Promise<void>(resolve => {
			otherFinished = resolve;
		});
		page.on('requestfinished', request => {
			if (request !== held && new URL(request.url()).pathname === '/api/runtime') otherFinished();
		});
		await page.route('**/api/runtime', async route => {
			const request = runtimeRequests++ === 0 ? 'first' : 'second';
			if (request === delayed) {
				held = route.request();
				await otherResponse;
				await new Promise(resolve => setTimeout(resolve, 250));
			}
			await route.fallback();
		});
		await page.goto('/');

		await expect(page.getByRole('heading', { name: 'Welcome to Agentgateway' })).toBeVisible();
	});
}

// #4608: neither surface sets gateways or port, so both land on the default gateway rather than
// the legacy 4000/3000 ports.
test('home labels surfaces on the implicit default gateway', async ({ page }) => {
	await mockGateway(page, {
		config: {},
		gateways: { default: { port: 8080 } },
		ui: { gateways: 'default' },
		llm: { models: [{ name: 'gpt-4', provider: 'openAI' }] },
		mcp: { targets: [{ name: 'time', mcp: { host: 'http://localhost:3001/mcp' } }] }
	});
	await page.goto('/');

	const surfaces = page.getByRole('region', { name: 'Gateway surfaces' });
	await expect(surfaces.getByText('Port 8080')).toHaveCount(2);
	await expect(surfaces.getByText(/Port (3000|4000)/)).toHaveCount(0);
});

test('home offers setup only for surfaces that need it', async ({ page }) => {
	await mockGateway(page, {
		config: {},
		gateways: { default: { port: 8080 } },
		llm: { models: [{ name: 'gpt-4', provider: 'openAI' }] },
		mcp: { gateways: 'default' }
	});
	await page.goto('/');

	const surfaces = page.getByRole('region', { name: 'Gateway surfaces' });
	await expect(surfaces.getByRole('link', { name: 'Set up servers' })).toBeVisible();
	await expect(surfaces.getByRole('link', { name: 'Manage models' })).toBeVisible();
	await expect(surfaces.getByRole('link', { name: 'Set up models' })).toHaveCount(0);
	await expect(surfaces.getByRole('link', { name: 'Manage gateways' })).toBeVisible();
	await expect(surfaces.getByRole('link', { name: 'Set up gateways' })).toHaveCount(0);
});

test('attaches traffic routes to gateways', async ({ page }) => {
	const gateway = await mockGateway(page, {
		gateways: {
			default: {
				port: 4000
			}
		},
		routes: []
	});
	await page.goto('/traffic/routes');

	await page.getByRole('button', { name: 'Add route' }).first().click();
	await page.getByPlaceholder('api').fill('api');
	await page.getByRole('button', { name: 'Save route' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	expect(gateway.postedConfigs[0].routes).toMatchObject([
		{
			gateways: 'default',
			name: 'api'
		}
	]);
});

test('migrates legacy HTTP binds to gateways', async ({ page }) => {
	const gateway = await mockGateway(page, populatedConfig());
	await page.goto('/traffic/gateways');

	await page.getByRole('button', { name: 'Review migration' }).click();
	await expect(page.getByRole('heading', { name: 'Migrate binds to gateways' })).toBeVisible();
	await page.getByRole('button', { name: 'Save', exact: true }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs[0] as {
		binds?: Array<{ port?: number }>;
		gateways?: Record<
			string,
			{
				port?: number;
				listeners?: Array<{ name?: string; hostname?: string }>;
			}
		>;
		routes?: Array<{ gateways?: string; name?: string }>;
		tcpRoutes?: Array<{ gateways?: string; name?: string }>;
	};
	expect(saved.gateways?.['port-8080']).toMatchObject({
		port: 8080,
		listeners: [{ name: 'public-http', hostname: 'example.com' }]
	});
	expect(saved.routes).toEqual(
		expect.arrayContaining([
			expect.objectContaining({
				gateways: 'port-8080/public-http',
				name: 'api'
			}),
			expect.objectContaining({
				gateways: 'port-8080/public-http',
				name: 'legacy-ai'
			})
		])
	);
	expect(saved.gateways?.['port-9090']).toMatchObject({
		port: 9090,
		listeners: [{ name: 'tcp', hostname: 'tcp.example.com' }]
	});
	expect(saved.tcpRoutes).toEqual(
		expect.arrayContaining([
			expect.objectContaining({
				gateways: 'port-9090/tcp',
				name: 'tcp-main'
			})
		])
	);
	expect(saved.binds).toBeUndefined();
});

for (const [name, eol] of [
	['LF', '\n'],
	['CRLF', '\r\n']
] as const) {
	test(`raw configuration round-trips comments in a ${name} configuration file`, async ({
		page
	}) => {
		const original = [
			'# Workshop gateway',
			'binds:',
			'- port: 8080 # inline',
			'  listeners: []',
			''
		].join(eol);
		const gateway = await mockGateway(page);
		await page.route('**/api/config/raw', async route => {
			if (route.request().method() !== 'GET' || gateway.postedRawConfigs.length > 0) {
				await route.fallback();
				return;
			}
			await route.fulfill({ status: 200, contentType: 'text/plain', body: original });
		});
		await page.goto('/raw-config');

		const save = page.getByRole('button', { name: 'Save', exact: true });
		await expect
			.poll(async () => page.evaluate(() => window.__rawConfigEditor?.getModel()?.getValue()), {
				timeout: 15_000
			})
			.toBe(original);
		await expect(save).toBeDisabled();
		expect(await page.evaluate(() => window.__rawConfigEditor?.getModel()?.getEOL())).toBe(eol);

		// Type a line through the editor so the appended text uses the model's line ending.
		await page.evaluate(() => {
			const editor = window.__rawConfigEditor;
			const model = editor?.getModel();
			if (!editor || !model) return;
			const lineNumber = model.getLineCount();
			editor.setPosition({ lineNumber, column: 1 });
			editor.focus();
		});
		await page.keyboard.type('# typed in Raw Configuration');
		await page.keyboard.press('Enter');
		const edited = `${original}# typed in Raw Configuration${eol}`;
		await expect(save).toBeEnabled();
		await save.click();

		await expect.poll(() => gateway.postedRawConfigs).toEqual([edited]);
		await expect(page.getByText('Configuration saved')).toBeVisible();
		await expect(save).toBeDisabled();
	});
}

test('raw configuration editor shows schema diagnostics', async ({ page }) => {
	await mockGateway(page);
	await page.goto('/raw-config');

	await expect(page.getByRole('heading', { name: 'Raw Configuration' })).toBeVisible();
	await expect
		.poll(async () => page.evaluate(() => Boolean(window.__rawConfigEditor?.getModel())), {
			timeout: 15_000
		})
		.toBe(true);
	await expect
		.poll(async () => page.evaluate(() => window.__rawConfigEditor?.getModel()?.getLanguageId()))
		.toBe('yaml');
	await expect
		.poll(async () =>
			page.evaluate(() =>
				window.__rawConfigMonaco?.languages.getLanguages().some(language => language.id === 'yaml')
			)
		)
		.toBe(true);
	await page.evaluate(() => {
		window.__rawConfigEditor?.getModel()?.setValue('notARealTopLevelField: true\n');
	});

	await expect
		.poll(
			async () =>
				page.evaluate(() => {
					const monaco = window.__rawConfigMonaco;
					const model = window.__rawConfigEditor?.getModel();
					return monaco && model
						? monaco.editor.getModelMarkers({ resource: model.uri }).length
						: 0;
				}),
			{ timeout: 15_000 }
		)
		.toBeGreaterThan(0);

	await page.evaluate(() => {
		window.__rawConfigEditor?.getModel()?.setValue('');
		window.__rawConfigEditor?.setPosition({ lineNumber: 1, column: 1 });
		window.__rawConfigEditor?.focus();
		window.__rawConfigEditor?.trigger('test', 'editor.action.triggerSuggest', {});
	});
	await expect(page.locator('.suggest-widget')).toBeVisible();
	await expect(page.locator('.suggest-widget')).toContainText('llm');
});

test('creates a weighted virtual model with a concrete wildcard target', async ({ page }) => {
	const gateway = await mockGateway(page, emptyConfigWithModels());
	await page.goto('/llm/models');

	await page.getByRole('button', { name: 'Add virtual model' }).click();
	await page.getByLabel('Virtual model name').fill('balanced');
	await expect(page.getByRole('button', { name: 'Save virtual model' })).toBeDisabled();

	await page.getByRole('combobox', { name: 'Model' }).fill('openai/gpt-5.4-nano');
	await page.getByRole('button', { name: 'Save virtual model' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const latest = gateway.postedConfigs[0] as {
		llm?: {
			virtualModels?: Array<{
				name: string;
				routing: {
					weighted?: { targets: Array<{ model: string; weight?: number }> };
				};
			}>;
		};
	};
	expect(latest.llm?.virtualModels?.[0]).toMatchObject({
		name: 'balanced',
		routing: {
			weighted: {
				targets: [{ model: 'openai/gpt-5.4-nano' }]
			}
		}
	});
});

test('dropdown menu fits its longest option', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();
	// A compact dropdown whose trigger only fits a short selected label.
	await page.addStyleTag({ content: '.client-fields .custom-select { width: 64px; }' });

	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	const menu = page.locator('.custom-select-menu');
	await expect(menu).toBeVisible();
	// antd animates the menu in; measure it once the appear transition ends.
	await expect(menu).not.toHaveClass(/ant-slide-up-appear/);
	const box = await menu.boundingBox();
	expect(box?.width).toBeGreaterThan(64);
	expect(box?.width).toBeLessThanOrEqual(420);
	const truncated = await menu
		.locator('.custom-select-copy > span')
		.evaluateAll(labels => labels.filter(label => label.scrollWidth > label.clientWidth).length);
	expect(truncated).toBe(0);

	// Filtering down to one option keeps the menu steady.
	await page.getByRole('combobox', { name: 'Model', exact: true }).fill('anthropic');
	await expect(page.getByRole('option')).toHaveCount(1);
	expect((await menu.boundingBox())?.width).toBe(box?.width);
});

test('dropdown menu stays on screen at the right edge', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();
	await page.addStyleTag({
		content:
			'.client-fields .custom-select { position: fixed; top: 80px; right: 8px; width: 64px; }'
	});

	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	await expect(page.locator('.custom-select-menu')).toBeVisible();
	// antd animates the menu in; measure it once the appear transition ends.
	await expect(page.locator('.custom-select-menu')).not.toHaveClass(/ant-slide-up-appear/);
	const box = await page.locator('.custom-select-menu').boundingBox();
	expect(box?.width).toBeGreaterThan(64);
	expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(page.viewportSize()?.width ?? 0);
	expect(box?.x).toBeGreaterThanOrEqual(0);
});

test('dropdown menu in a drawer', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	await page.goto('/mcp/servers');
	await page.getByRole('button', { name: 'Add server' }).first().click();
	const serverType = page.getByRole('combobox', { name: 'Server type', exact: true });
	const menu = page.locator('.custom-select-menu:visible');
	const trigger = page.locator('.custom-select').filter({ has: serverType });
	const drawerBody = page.locator('.drawer-body');

	// A full-width form dropdown keeps a menu matching its trigger.
	await serverType.click();
	await expect(menu).toBeVisible();
	// antd animates the menu in; measure it once the appear transition ends.
	await expect(menu).not.toHaveClass(/ant-slide-up-appear/);
	expect((await menu.boundingBox())?.width).toBe((await trigger.boundingBox())?.width);
	await serverType.press('Escape');
	await expect(menu).toHaveCount(0);

	// A compact one at the drawer's right edge stays inside without adding a horizontal scrollbar.
	await page.addStyleTag({
		content:
			'.drawer-body .custom-select:has(input[aria-label="Server type"]) { width: 64px; margin-left: auto; }'
	});
	await serverType.click();
	await expect(menu).toBeVisible();
	// antd animates the menu in; measure it once the appear transition ends.
	await expect(menu).not.toHaveClass(/ant-slide-up-appear/);
	const box = await menu.boundingBox();
	const bodyBox = await drawerBody.boundingBox();
	expect(box?.width).toBeGreaterThan(64);
	expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(
		(bodyBox?.x ?? 0) + (bodyBox?.width ?? 0)
	);
	const scrolls = await drawerBody.evaluate(body => body.scrollWidth > body.clientWidth);
	expect(scrolls).toBe(false);
});

test('trims whitespace from a new model name and explicit model', async ({ page }) => {
	const gateway = await mockGateway(page, populatedConfig());
	await page.goto('/llm/models');

	await page.getByRole('button', { name: 'Add model' }).first().click();
	await page.locator('.provider-tile', { hasText: 'openai-shared' }).click();
	await page
		.locator('label')
		.filter({ has: page.getByRole('radio', { name: 'Custom', exact: true }) })
		.click();
	await page.getByLabel('Incoming model match').fill('  my-model ');
	await page
		.locator('label')
		.filter({ has: page.getByRole('radio', { name: 'Explicit', exact: true }) })
		.click();
	await page.getByRole('combobox', { name: 'Explicit outgoing model' }).fill('  gpt-4o-mini ');
	await page.getByRole('button', { name: 'Save model' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const latest = gateway.postedConfigs[0] as {
		llm?: { models?: Array<{ name: string; params?: { model?: string | null } }> };
	};
	const added = latest.llm?.models?.find(model => model.name.trim() === 'my-model');
	expect(added?.name).toBe('my-model');
	expect(added?.params?.model).toBe('gpt-4o-mini');
});

test('XDS mode lists models from the config dump as read-only', async ({ page }) => {
	const gateway = await mockXdsGateway(page);
	await page.goto('/llm/models');

	const nav = page.getByRole('navigation', { name: 'Primary' });
	await expect(nav.getByRole('link', { name: 'Models' })).toBeVisible();
	await expect(nav.getByRole('link', { name: 'Providers' })).toHaveCount(0);
	await expect(
		page.getByText('Read-only model inventory from the active gateway dump.')
	).toBeVisible();
	await expect(page.getByRole('button', { name: 'Add model' })).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Add virtual model' })).toHaveCount(0);

	const rows = page.locator('.dump-models-table tbody tr');
	await expect(rows).toHaveCount(5);
	const row = (key: string) => rows.filter({ has: page.getByText(key, { exact: true }) });

	await expect(row('default/gpt-4o.llm')).toContainText('Concrete');
	await expect(row('default/gpt-4o.llm')).toContainText('public');
	await expect(row('default/gpt-4o.llm')).toContainText('default/gpt-4o/backend.llm');
	await expect(row('default/gpt-4o.llm')).toContainText('default/model-gateway.llm');
	await expect(row('default/llama.llm')).toContainText('internal');
	await expect(row('default/llama.llm')).toContainText('default/llama/backend.llm');
	await expect(row('default/smart.llm')).toContainText('Virtual');
	await expect(row('default/smart.llm')).toContainText('2 weighted targets');
	await expect(row('default/smart.llm')).toContainText('gpt-4o (80), does-not-exist (20) invalid');
	await expect(row('default/tiered.llm')).toContainText('1 rule, fallback');
	await expect(row('default/tiered.llm')).toContainText('gpt-4o, llama');
	await expect(row('default/resilient.llm')).toContainText('Failover');
	await expect(row('default/resilient.llm').getByRole('link')).toHaveText('7');
	await expect(row('default/resilient.llm')).toContainText('default/resilient/backend.llm');

	await page.getByRole('button', { name: 'View smart' }).click();
	const drawer = page.getByRole('dialog', { name: 'smart' });
	await expect(drawer).toBeVisible();
	await expect(drawer).toContainText('does-not-exist');
	await drawer.getByRole('button', { name: 'Close' }).click();
	await expect(drawer).toHaveCount(0);

	expect(gateway.writeRequests).toEqual([]);
});

test('XDS mode shows an empty model inventory', async ({ page }) => {
	await mockXdsGateway(page, xdsDump([]));
	await page.goto('/llm/models');

	await expect(page.getByText('No models are present in the active gateway dump.')).toBeVisible();
	await expect(page.locator('.dump-models-table')).toHaveCount(0);
});

test('XDS mode counts targetRef policies on dump routes', async ({ page }) => {
	const route = (name: string, ruleName: string | null, path: string) => ({
		key: `demo-ns/${name}.${ruleName ?? 'default'}.demo-listener`,
		name,
		namespace: 'demo-ns',
		ruleName,
		kind: 'HTTPRoute',
		matches: [{ path: { pathPrefix: path } }],
		backends: []
	});
	const routes = [
		route('demo-route', 'rule-a', '/a'),
		route('demo-route', 'rule-b', '/b'),
		route('other-route', null, '/other')
	];
	const dump = xdsDump([]);
	dump.binds = [
		{
			key: '8080/demo-ns/demo-gw',
			address: '[::]:8080',
			protocol: 'http',
			tunnelProtocol: 'direct',
			mode: 'standard',
			listeners: {
				'demo-ns/demo-gw.demo-listener': {
					key: 'demo-ns/demo-gw.demo-listener',
					gatewayName: 'demo-gw',
					gatewayNamespace: 'demo-ns',
					listenerName: 'demo-listener',
					hostname: '',
					protocol: 'HTTP',
					routes: Object.fromEntries(routes.map(r => [r.key, r]))
				}
			}
		}
	];
	dump.policies = [
		{
			key: 'traffic/demo-ns/demo-route-authz',
			target: { route: { name: 'demo-route', namespace: 'demo-ns', kind: 'HTTPRoute' } }
		},
		{
			key: 'traffic/demo-ns/demo-rule-a-timeout',
			target: {
				route: { name: 'demo-route', namespace: 'demo-ns', ruleName: 'rule-a', kind: 'HTTPRoute' }
			}
		}
	];
	await mockXdsGateway(page, dump);
	await page.goto('/traffic/routes');

	const policyCount = (name: string) =>
		page
			.getByRole('row')
			.filter({ has: page.getByText(name, { exact: true }) })
			.getByRole('cell')
			.nth(5);
	await expect(policyCount('rule-a')).toHaveText('2');
	await expect(policyCount('rule-b')).toHaveText('1');
	await expect(policyCount('other-route')).toHaveText('0');

	await page.getByRole('button', { name: 'View rule-a' }).click();
	await expect(
		page
			.getByRole('dialog', { name: 'rule-a' })
			.locator('.drawer-summary-list > div', { hasText: 'Policies' })
			.locator('strong')
	).toHaveText('2');
});

test('XDS mode offers Client Setup with models from the config dump', async ({ page }) => {
	const gateway = await mockXdsGateway(page);
	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();

	const nav = page.getByRole('navigation', { name: 'Primary' });
	const llmSetup = nav.locator('a[href="/access/client-setup"]');
	await expect(llmSetup).toBeVisible();
	await expect(llmSetup).toHaveAccessibleName('Client Setup');

	await expect(page.getByText('Enter the gateway base URL')).toBeVisible();

	const modelInput = page.getByRole('combobox', { name: 'Model', exact: true });
	await expect(modelInput).toHaveValue('');
	await page.getByRole('button', { name: 'Show Model options' }).click();
	const modelOptions = page.getByRole('listbox');
	await expect(modelOptions.getByRole('option')).toHaveText([
		'gpt-4o',
		'resilient',
		'smart',
		'tiered'
	]);
	await modelOptions.getByRole('option', { name: 'smart' }).click();
	await expect(modelInput).toHaveValue('smart');

	await modelInput.fill('custom/model-x');
	await expect(modelInput).toHaveValue('custom/model-x');

	await page.getByLabel('Gateway base URL').fill('https://gw.example.com/llm');
	await expect(page.getByText('Enter the gateway base URL')).toHaveCount(0);
	await expect(page.locator('.client-code-block')).toContainText('https://gw.example.com/llm/v1');

	expect(gateway.writeRequests).toEqual([]);
});

test('XDS mode Client Setup keeps a cleared model and asks for a concrete name', async ({
	page
}) => {
	await mockXdsGateway(page, xdsDump([...xdsDumpModels(), xdsWildcardModel()]));
	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();
	await page.getByLabel('Gateway base URL').fill('https://gw.example.com');

	const modelInput = page.getByRole('combobox', { name: 'Model', exact: true });
	const snippet = page.locator('.client-code-block');

	await modelInput.fill('');
	await modelInput.press('Escape');
	await expect(modelInput).toHaveValue('');
	await expect(snippet).toHaveCount(0);

	await modelInput.fill('gpt-5-*');
	await modelInput.press('Escape');
	const specificModel = page.getByRole('textbox', { name: 'Specific model' });
	await expect(specificModel).toBeVisible();
	await expect(snippet).toHaveCount(0);

	await specificModel.fill('nano');
	await expect(snippet).toContainText('gpt-5-nano');
});

test('Client Setup hides client snippets until the gateway URL is set', async ({ page }) => {
	await mockXdsGateway(page);
	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();

	await page.getByRole('combobox', { name: 'Model', exact: true }).fill('gpt-4o');
	await page.getByLabel('Gateway base URL').fill('https://example.com');
	await expect(page.locator('.client-code-block')).toBeVisible();

	await page.getByLabel('Gateway base URL').fill('');

	await expect(page.getByText('Enter the gateway base URL')).toBeVisible();
	await expect(page.locator('.client-code-block')).toHaveCount(0);
});

test('native Field hint describes its input and label focuses it', async ({ page }) => {
	await mockXdsGateway(page);
	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();

	const baseUrl = page.getByLabel('Gateway base URL');
	await expect(baseUrl).toHaveAccessibleDescription(
		'Enter the URL your clients use, including any route prefix.'
	);
	await page.getByText('Gateway base URL', { exact: true }).click();
	await expect(baseUrl).toBeFocused();
});

test('Field without a hint has no description reference', async ({ page }) => {
	await mockGateway(page);
	await page.goto('/llm/playground');

	const userMessage = page.getByLabel('User message');
	await expect(userMessage).toBeVisible();
	await expect(userMessage).not.toHaveAttribute('aria-describedby');
});

test('render-prop Field hint describes its input', async ({ page }) => {
	await mockXdsGateway(page, xdsDump([...xdsDumpModels(), xdsWildcardModel()]));
	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();

	const model = page.getByRole('combobox', { name: 'Model', exact: true });
	await model.fill('gpt-5-*');
	await model.press('Escape');
	await expect(page.getByRole('textbox', { name: 'Specific model' })).toHaveAccessibleDescription(
		'Enter the model name after the prefix.'
	);
});

test('catalog composite describes its focused input and label focuses it', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();

	const specificModel = page.getByRole('combobox', { name: 'Specific model' });
	await expect(specificModel).toHaveAccessibleDescription('Choose a model or type its name.');
	await page.getByText('Specific model', { exact: true }).click();
	await expect(specificModel).toBeFocused();
	await expect(page.getByRole('listbox')).toBeVisible();
});

test('region composite describes its focused input and label focuses it', async ({ page }) => {
	const config = populatedConfig();
	const llm = config.llm as { providers: unknown[] };
	llm.providers = [
		{
			name: 'vertex-native',
			provider: 'vertex',
			params: { vertexProject: 'project', vertexRegion: 'us-central1' }
		}
	];
	await mockGateway(page, config);
	await page.goto('/llm/models');
	await page
		.getByRole('row', { name: /vertex-native/ })
		.getByRole('button', { name: 'Edit provider' })
		.click();

	const region = page.getByRole('combobox', { name: 'Vertex region' });
	await expect(region).toHaveAccessibleDescription(
		'Optional. If unset, Vertex uses global. Google Cloud region to use for the Vertex AI provider.'
	);
	await page.getByText('Vertex region', { exact: true }).click();
	await expect(region).toBeFocused();
});

test('Playground Specific model hint describes the wildcard input', async ({ page }) => {
	await mockGateway(page);
	await page.goto('/llm/playground');

	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	await page.getByRole('option', { name: 'openai/*' }).click();
	await expect(page.getByRole('combobox', { name: 'Specific model' })).toHaveAccessibleDescription(
		'Model uses a wildcard; specify the specific model.'
	);
});

test('OIDC empty Issuer validation describes the Issuer input', async ({ page }) => {
	await mockGateway(page);
	await page.goto('/llm/policies');

	await page.getByText('OIDC', { exact: true }).click();
	await page.getByRole('button', { name: 'Save policy' }).click();
	await expect(page.getByRole('textbox', { name: 'Issuer' })).toHaveAccessibleDescription(
		'Required Issuer used for discovery and ID token validation.'
	);
});

test('Google issuer preset fills the JWKS URL', async ({ page }) => {
	await mockGateway(page);
	await page.goto('/mcp/policies');

	await page.getByText('MCP authentication', { exact: true }).click();
	await page.getByRole('toolbar', { name: 'Issuer presets' }).getByText('Google').click();
	await expect(page.getByRole('textbox', { name: 'Issuer' })).toHaveValue(
		'https://accounts.google.com'
	);
	await page.getByRole('button', { name: /Signing keys/ }).click();
	await expect(page.getByRole('textbox', { name: 'JWKS URL' })).toHaveValue(
		'https://www.googleapis.com/oauth2/v3/certs'
	);
});

test('hybrid model edits use the unified resource API', async ({ page }) => {
	const config = emptyConfig();
	const llm = config.llm as { models: Array<Record<string, unknown>> };
	llm.models = [
		{
			name: 'file-model',
			provider: 'openai',
			params: { model: 'gpt-file' }
		}
	];
	delete (llm as Record<string, unknown>).providers;
	delete (llm as Record<string, unknown>).virtualModels;
	const gateway = await mockGateway(page, config);
	const resourceWrites: Array<Record<string, unknown>> = [];
	const dbResource = {
		kind: 'llm.model',
		id: 'db-model-id',
		value: {
			id: 'db-model-id',
			name: 'db-model',
			provider: 'openai',
			params: { model: 'gpt-db' }
		},
		source: 'database',
		revision: 1,
		createdAt: '2026-07-10T00:00:00Z',
		updatedAt: '2026-07-10T00:00:00Z'
	};

	gateway.useHybridStore();
	await page.route('**/api/config/resources**', async route => {
		if (route.request().method() === 'GET') {
			const kind = new URL(route.request().url()).pathname.split('/').at(-1);
			const filter = kind === 'resources' ? undefined : kind;
			const resources = fileResources(config, filter);
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					resources: !filter || filter === dbResource.kind ? [...resources, dbResource] : resources
				})
			});
			return;
		}
		if (route.request().method() === 'PUT') {
			const request = route.request().postDataJSON() as {
				value: Record<string, unknown>;
			};
			const value = request.value;
			resourceWrites.push(value);
			dbResource.value = value as typeof dbResource.value;
			dbResource.revision += 1;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({ resources: [dbResource] })
			});
			return;
		}
		await route.fallback();
	});

	await page.goto('/llm/models');

	const fileRow = page.getByRole('row', { name: /file-model/ });
	const databaseRow = page.getByRole('row', { name: /db-model/ });
	await expect(fileRow.getByText('File', { exact: true })).toBeVisible();
	await expect(databaseRow.getByText('Database', { exact: true })).toBeVisible();

	await fileRow.getByRole('button', { name: 'Edit model' }).click();
	await page.getByLabel('Incoming model match').fill('file-model-renamed');
	await page.getByRole('button', { name: 'View diff' }).click();
	const diffDrawer = page.locator('.drawer.nested');
	await expect(diffDrawer.getByRole('heading', { name: 'Model resource diff' })).toBeVisible();
	await expect(diffDrawer.getByRole('button', { name: 'Save' })).toBeDisabled();
	expect(resourceWrites).toHaveLength(0);
	await diffDrawer.getByRole('button', { name: 'Close' }).first().click();
	await page.getByRole('button', { name: 'Close' }).first().click();
	await page.getByRole('button', { name: 'Discard changes' }).click();

	await databaseRow.getByRole('button', { name: 'Edit model' }).click();
	await page.getByLabel('Incoming model match').fill('db-model-renamed');
	await page.getByRole('button', { name: 'View diff' }).click();
	await expect(diffDrawer.getByRole('heading', { name: 'Model resource diff' })).toBeVisible();
	await diffDrawer.getByRole('button', { name: 'Close' }).first().click();
	await page.getByRole('button', { name: 'Save model' }).click();

	await expect.poll(() => resourceWrites.length).toBe(1);
	expect(resourceWrites[0]).toMatchObject({
		id: 'db-model-id',
		name: 'db-model-renamed'
	});

	await page.goto('/access/client-setup');
	await page.getByRole('button', { name: 'curl', exact: true }).click();
	await expect(page.locator('.client-code-block')).toHaveCount(0);
	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	await expect(page.getByRole('option', { name: 'db-model-renamed' })).toBeVisible();
	await page.getByRole('option', { name: 'db-model-renamed' }).click();

	const clientRecipe = page.locator('.client-recipe-card');
	await expect(clientRecipe).not.toContainText('Authorization: Bearer');
	await expect(clientRecipe).not.toContainText('agw_sk_...');
	await page.getByRole('button', { name: 'All clients' }).click();
	await page.getByRole('button', { name: 'OpenAI JavaScript SDK' }).click();

	await expect(clientRecipe).toContainText('dummy_key');

	await page.goto('/llm/playground');
	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	await expect(page.getByRole('option', { name: 'db-model-renamed' })).toBeVisible();
});

test('database-backed MCP servers are available across hybrid UI pages', async ({ page }) => {
	const config = emptyConfig();
	const fileTarget = { name: 'db-weather', mcp: { host: 'http://file-weather.example/mcp' } };
	const endpoints = [{ path: '/ops/mcp', targets: [fileTarget] }];
	config.mcp = { endpoints };
	const gateway = await mockGateway(page, config);
	const resources = [
		{
			kind: 'mcp.target',
			id: 'db-weather',
			value: {
				name: 'db-weather',
				mcp: { host: 'http://weather.example/mcp' }
			},
			source: 'database',
			revision: 1,
			createdAt: '2026-07-23T00:00:00Z',
			updatedAt: '2026-07-23T00:00:00Z'
		},
		{
			kind: 'mcp.settings',
			id: 'default',
			value: { port: 3000 },
			source: 'database',
			revision: 1,
			createdAt: '2026-07-23T00:00:00Z',
			updatedAt: '2026-07-23T00:00:00Z'
		},
		{
			kind: 'mcp.policy',
			id: '/policy/mcp:cors',
			value: { allowOrigins: ['*'] },
			source: 'database'
		}
	];
	const writes: Array<Record<string, unknown>> = [];

	gateway.useHybridStore();
	await page.route('**/api/config/resources**', async route => {
		const pathname = new URL(route.request().url()).pathname;
		if (route.request().method() === 'GET') {
			const kind = pathname.split('/api/config/resources/')[1];
			const listed = [
				{
					kind: 'mcp.target',
					id: '/ops/mcp:db-weather',
					source: 'file',
					value: { ...fileTarget, endpoint: '/ops/mcp' }
				},
				...resources
			].filter(resource => !kind || resource.kind === kind);
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({ resources: listed })
			});
			return;
		}
		if (route.request().method() === 'PUT' && pathname.endsWith('/mcp.target')) {
			const request = route.request().postDataJSON() as {
				resources: Array<{ value: Record<string, unknown> }>;
			};
			writes.push(request.resources[0].value);
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({ resources: [] })
			});
			return;
		}
		await route.fallback();
	});

	await page.goto('/mcp/playground');
	// The form renders once targets have loaded, so the empty-state check is meaningful.
	await expect(page.getByRole('button', { name: 'Initialize', exact: true })).toBeVisible();
	await expect(page.getByText('No MCP servers yet')).toHaveCount(0);

	await page.goto('/');
	await expect(page.getByText('2 configured servers')).toBeVisible();

	await page.goto('/mcp/servers');
	const defaultGroup = page.locator('.mcp-endpoint-panel').filter({
		has: page.getByRole('heading', { name: '/mcp', exact: true })
	});
	const fileGroup = page.locator('.mcp-endpoint-panel').filter({
		has: page.getByRole('heading', { name: '/ops/mcp', exact: true })
	});
	await expect(defaultGroup.getByRole('button', { name: 'Delete server' })).toBeEnabled();
	await expect(fileGroup.getByRole('button', { name: 'Delete server' })).toBeDisabled();
	const policyGroup = page.locator('.mcp-endpoint-panel').filter({
		has: page.getByRole('heading', { name: '/policy/mcp' })
	});
	await expect(policyGroup.getByText('1 override')).toBeVisible();
	await defaultGroup.getByRole('button', { name: 'Add server' }).click();
	await page.getByLabel('Server name').fill('db-search');
	await expect(page.getByRole('button', { name: 'Save server' })).toBeEnabled();
	await page.getByRole('button', { name: 'Save server' }).click();

	await expect.poll(() => writes.length).toBe(1);
	expect(writes[0]).toMatchObject({ name: 'db-search' });
	expect(gateway.postedConfigs).toHaveLength(0);
});

test('creates an OpenAPI MCP target', async ({ page }) => {
	const gateway = await mockGateway(page, emptyConfig());
	await page.goto('/mcp/servers');

	await page.getByRole('button', { name: 'Add server' }).first().click();
	await page.getByLabel('Server name').fill('weather');
	await page.getByRole('combobox', { name: 'Server type' }).click();
	await page
		.locator('.custom-select-menu .ant-select-item-option')
		.filter({ hasText: 'OpenAPI' })
		.click();
	for (const name of ['URL', 'Schema']) {
		const label = page.locator('.field-label > label').filter({ hasText: new RegExp(`^${name}$`) });
		await expect(label).toBeVisible();
		await expect(
			label.locator('button, input, meter, output, progress, select, textarea')
		).toHaveCount(0);
	}
	await page.getByRole('textbox', { name: 'URL', exact: true }).fill('http://localhost:8101/mcp');
	await page
		.getByRole('textbox', { name: 'Schema', exact: true })
		.fill('https://example.com/weather-openapi.json');
	await page.getByRole('button', { name: 'Save server' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs.at(-1) as { mcp?: { targets?: unknown[] } };
	expect(saved.mcp?.targets?.[0]).toEqual({
		name: 'weather',
		openapi: {
			host: 'http://localhost:8101/mcp',
			schema: { url: 'https://example.com/weather-openapi.json' }
		}
	});
});

test('editing an OpenAPI MCP target preserves its schema', async ({ page }) => {
	const config = emptyConfig();
	(config.mcp as { targets?: unknown[] }).targets = [
		{
			name: 'invoices',
			openapi: {
				host: 'http://localhost:8102/openapi',
				schema: { url: 'https://example.com/invoices-openapi.json' }
			}
		}
	];
	const gateway = await mockGateway(page, config);
	await page.goto('/mcp/servers');

	await page
		.getByRole('row', { name: /invoices/ })
		.getByRole('button', { name: 'Edit server' })
		.click();
	await page.getByLabel('Server name').fill('invoices-v2');
	await page.getByRole('button', { name: 'Save server' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs.at(-1) as { mcp?: { targets?: unknown[] } };
	expect(saved.mcp?.targets?.[0]).toEqual({
		name: 'invoices-v2',
		openapi: {
			host: 'http://localhost:8102/openapi',
			schema: { url: 'https://example.com/invoices-openapi.json' }
		}
	});
});

test('hybrid MCP settings only lock file-owned fields', async ({ page }) => {
	const config = emptyConfig();
	config.mcp = {
		port: 3000,
		targets: [],
		policies: {}
	};
	const gateway = await mockGateway(page, config);
	const writes: Array<Record<string, unknown>> = [];

	gateway.useHybridStore();
	const legacyRequests: string[] = [];
	await page.route(/\/api\/config(?:\/raw)?(?:\?waitForReload=true)?$/, route => {
		legacyRequests.push(new URL(route.request().url()).pathname);
		return route.fulfill({ status: 503 });
	});
	await page.route('**/api/config/resources**', async route => {
		const pathname = new URL(route.request().url()).pathname;
		if (route.request().method() === 'GET') {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					resources: pathname.endsWith('/mcp.settings')
						? [
								{
									kind: 'mcp.settings',
									id: 'default',
									source: 'file',
									value: { port: 3000 }
								},
								{
									kind: 'mcp.settings',
									id: 'default',
									source: 'database',
									value: { statefulMode: 'stateful' }
								}
							]
						: []
				})
			});
			return;
		}
		if (route.request().method() === 'PUT' && pathname.endsWith('/mcp.settings')) {
			const request = route.request().postDataJSON() as {
				resources: Array<{ value: Record<string, unknown> }>;
			};
			writes.push(request.resources[0].value);
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({ resources: [] })
			});
			return;
		}
		await route.fallback();
	});

	await page.goto('/mcp/servers');
	await page.getByRole('button', { name: 'Settings' }).click();
	await expect(page.getByRole('textbox', { name: /Port/ })).toBeDisabled();
	await page.getByRole('button', { name: /MCP behavior/ }).click();
	await expect(page.getByRole('combobox', { name: 'State mode' })).toBeEnabled();
	await expect(page.getByText('Stateful', { exact: true })).toBeVisible();
	await page.getByRole('combobox', { name: 'State mode' }).click();
	await page.getByRole('option', { name: 'Stateless' }).click();
	await page.getByRole('button', { name: 'Save settings' }).click();

	await expect.poll(() => writes.length).toBe(1);
	expect(writes[0]).toEqual({ statefulMode: 'stateless' });
	expect(gateway.postedConfigs).toHaveLength(0);
	expect(legacyRequests).toEqual([]);
});

for (const filePort of [false, true]) {
	test(`hybrid LLM settings save to the database (filePort=${filePort})`, async ({ page }) => {
		// The file may set the port; tls only comes from the llm.settings row.
		const config = populatedConfig();
		const fileLlm = config.llm as Record<string, unknown>;
		if (!filePort) delete fileLlm.port;
		const settings = [
			{
				kind: 'llm.settings',
				id: 'default',
				value: { port: 4000, tls: { cert: 'cert.pem', key: 'key.pem' } },
				source: 'database'
			},
			...(filePort
				? [{ kind: 'llm.settings', id: 'default', value: { port: fileLlm.port }, source: 'file' }]
				: [])
		];
		const gateway = await mockGateway(page, config);
		const writes: Array<Record<string, unknown>> = [];

		gateway.useHybridStore();
		await page.route('**/api/config/resources**', async route => {
			const { pathname } = new URL(route.request().url());
			if (route.request().method() === 'GET' && pathname.endsWith('/llm.settings')) {
				await route.fulfill({
					status: 200,
					contentType: 'application/json',
					body: JSON.stringify({ resources: settings })
				});
				return;
			}
			if (route.request().method() === 'PUT' && pathname.endsWith('/llm.settings')) {
				const request = route.request().postDataJSON() as {
					resources: Array<{ value: Record<string, unknown> }>;
				};
				writes.push(request.resources[0].value);
				await route.fulfill({
					status: 200,
					contentType: 'application/json',
					body: JSON.stringify({ resources: [] })
				});
				return;
			}
			await route.fallback();
		});

		await page.goto('/');
		await page.getByRole('button', { name: 'Settings' }).first().click();
		const port = page.getByRole('textbox', { name: /Port/ });
		if (filePort) {
			await expect(port).toBeDisabled();
			await expect(page.getByRole('button', { name: 'Save settings' })).toBeDisabled();
			expect(writes).toHaveLength(0);
		} else {
			await port.fill('4100');
			await page.getByRole('button', { name: 'Save settings' }).click();
			await expect.poll(() => writes.length).toBe(1);
			expect(writes[0]).toEqual({ port: 4100, tls: { cert: 'cert.pem', key: 'key.pem' } });
		}
		expect(gateway.postedConfigs).toHaveLength(0);
	});
}

test('hybrid file-owned API key policy is read-only', async ({ page }) => {
	const config = emptyConfig();
	const policies = (config.llm as Record<string, unknown>).policies as Record<string, unknown>;
	policies.apiKey = { mode: 'strict', keys: [] };
	const gateway = await mockGateway(page, config);
	gateway.useHybridStore();

	await page.goto('/llm/policies#apiKey');
	const drawer = page.locator('.drawer');
	await expect(drawer.getByRole('button', { name: 'Save policy' })).toBeDisabled();
	await expect(drawer.getByRole('button', { name: 'Delete policy' })).toBeDisabled();
	expect(gateway.postedConfigs).toHaveLength(0);
});

test('new hybrid traffic gateways save as database resources', async ({ page }) => {
	const gateway = await mockGateway(page, emptyConfig());
	const resources = [
		{
			kind: 'traffic.gateway',
			id: 'db-public',
			value: { name: 'db-public', port: 8080 },
			source: 'database',
			revision: 1,
			createdAt: '2026-07-23T00:00:00Z',
			updatedAt: '2026-07-23T00:00:00Z'
		}
	];
	const writes: Array<Record<string, unknown>> = [];

	gateway.useHybridStore();
	await page.route('**/api/config/resources**', async route => {
		if (route.request().method() === 'GET') {
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({ resources })
			});
			return;
		}
		if (
			route.request().method() === 'PUT' &&
			new URL(route.request().url()).pathname.endsWith('/traffic.gateway')
		) {
			const request = route.request().postDataJSON() as {
				resources: Array<{ value: Record<string, unknown> }>;
			};
			writes.push(request.resources[0].value);
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({ resources: [] })
			});
			return;
		}
		await route.fallback();
	});

	await page.goto('/traffic/gateways');
	await expect(page.getByRole('heading', { name: 'db-public' })).toBeVisible();
	await page.getByRole('button', { name: 'Add gateway' }).first().click();
	const drawer = page.locator('.drawer');
	await drawer.getByLabel('Name', { exact: true }).fill('db-internal');
	await expect(drawer.getByRole('button', { name: 'Save gateway' })).toBeEnabled();
	await drawer.getByRole('button', { name: 'Save gateway' }).click();

	await expect.poll(() => writes.length).toBe(1);
	expect(writes[0]).toMatchObject({ name: 'db-internal' });
	expect(gateway.postedConfigs).toHaveLength(0);
});

test('hybrid LLM and UI policies are stored as individual resources', async ({ page }) => {
	const config = emptyConfig();
	delete (config.llm as Record<string, unknown>).policies;
	const mcp = config.mcp as Record<string, unknown>;
	mcp.port = 3000;
	mcp.targets = [{ name: 'time', mcp: { host: 'http://localhost:3001/mcp' } }];
	const mcpPolicies = mcp.policies as Record<string, unknown>;
	mcpPolicies.cors = { allowOrigins: [] };
	config.gateways = { default: { port: 8080 } };
	config.ui = { gateways: 'default' };
	const gateway = await mockGateway(page, config);
	const resources: Array<Record<string, unknown>> = [
		{
			kind: 'ui.policy',
			id: 'oidc',
			value: { issuer: 'https://idp.example.com' },
			source: 'database',
			revision: 1,
			createdAt: '2026-07-23T00:00:00Z',
			updatedAt: '2026-07-23T00:00:00Z'
		},
		{
			kind: 'llm.policy',
			id: 'apiKey',
			value: { mode: 'optional' },
			source: 'database',
			revision: 1,
			createdAt: '2026-07-23T00:00:00Z',
			updatedAt: '2026-07-23T00:00:00Z'
		}
	];
	const writes: Array<{ kind: string; id: string; value: unknown }> = [];

	gateway.useHybridStore();
	await page.route('**/api/config/resources**', async route => {
		const request = route.request();
		if (request.method() === 'GET') {
			// A kind lists its file resources along with the database ones.
			const [, kind] = new URL(request.url()).pathname.split('/api/config/resources/');
			const listed = kind ? decodeURIComponent(kind) : undefined;
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({
					resources: [
						...fileResources(config, listed),
						...resources.filter(resource => !listed || resource.kind === listed)
					]
				})
			});
			return;
		}
		if (request.method() === 'PUT') {
			const parts = new URL(request.url()).pathname.split('/');
			const kind = decodeURIComponent(parts.at(-2) ?? '');
			const id = decodeURIComponent(parts.at(-1) ?? '');
			const { value } = request.postDataJSON() as { value: unknown };
			writes.push({ kind, id, value });
			resources.push({
				kind,
				id,
				value,
				source: 'database',
				revision: 1,
				createdAt: '2026-07-23T00:00:00Z',
				updatedAt: '2026-07-23T00:00:00Z'
			});
			await route.fulfill({
				status: 200,
				contentType: 'application/json',
				body: JSON.stringify({ resources: [resources.at(-1)] })
			});
			return;
		}
		await route.fallback();
	});

	await page.goto('/');
	await expect(page.getByText(/^LLM( and MCP)? (does|do) not require sign-in$/)).toBeVisible();

	await page.goto('/llm/playground');
	await page.getByRole('button', { name: 'Apply CORS' }).click();
	await expect.poll(() => writes.length).toBe(1);
	expect(writes[0]).toMatchObject({ kind: 'llm.policy', id: 'cors' });
	await expect(page.getByText('Browser access is not allowed')).toHaveCount(0);

	await page.goto('/mcp/playground');
	await expect(page.getByRole('link', { name: 'Configure CORS' })).toHaveAttribute(
		'href',
		'/mcp/policies#cors'
	);

	await page.goto('/access/authentication');
	await expect(page.locator('#apiKey').getByRole('button', { name: 'Set up' })).toBeDisabled();
	await page.getByRole('button', { name: 'Edit UI sign-in' }).click();
	await expect(page.locator('.drawer')).toContainText('UI sign-in · OIDC');
	await expect(page.getByRole('radio', { name: 'Session or bearer' })).toBeChecked();
	await page.goto('/settings/ui');
	await expect(page.getByRole('button', { name: 'Edit UI sign-in' })).toHaveCount(0);
	await page.getByText('CORS', { exact: true }).click();
	await page.getByRole('button', { name: 'Add current origin' }).click();
	await page.getByRole('button', { name: 'Save policy' }).click();
	await expect.poll(() => writes.length).toBe(2);
	expect(writes[1]).toMatchObject({ kind: 'ui.policy', id: 'cors' });
	expect(gateway.postedConfigs).toHaveLength(0);
});

test('hybrid pages surface configuration database errors', async ({ page }) => {
	const gateway = await mockGateway(page);
	gateway.useHybridStore();
	await page.route('**/api/config/resources**', route =>
		route.fulfill({
			status: 503,
			contentType: 'application/json',
			body: JSON.stringify('configuration database unavailable')
		})
	);

	await page.goto('/');
	await expect(page.getByText('Configuration API unavailable', { exact: true })).toBeVisible();

	await page.goto('/access/authentication');
	await expect(page.getByText('Could not load authentication settings')).toBeVisible();
	await expect(page.getByText('No sign-in required')).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Set up' })).toHaveCount(0);

	await page.goto('/llm/playground');
	await expect(page.getByText('Configuration API unavailable', { exact: true })).toBeVisible();
	await expect(page.getByText('No configured models')).toHaveCount(0);

	await page.goto('/mcp/playground');
	await expect(page.getByText('Configuration API unavailable', { exact: true })).toBeVisible();
	await expect(page.getByText('No MCP servers yet')).toHaveCount(0);
});

test('distinguishes same-named global and LLM-only API keys when revealing a key', async ({
	page
}) => {
	const config = sameOriginGatewayConfig();
	config.gateways = { public: { port: 8080, apiKey: { mode: 'permissive' } } };
	config.mcp = { ...(config.mcp as object), policies: { requireAuthentication: ['apiKey'] } };
	config.apiKeys = [{ key: 'global-example-123456789', metadata: { name: 'Test key' } }];
	await mockGateway(page, config);
	await page.goto('/access/api-keys');
	await expect(
		page.locator('.key-access .auth-summary-item').filter({ hasText: 'MCP' })
	).toHaveText('MCPAccepted');
	await expect(page.getByRole('link', { name: 'Change' })).toHaveAttribute(
		'href',
		'/access/authentication#apiKey'
	);
	const legacy = page.getByRole('row').filter({ hasText: 'LLM only' });
	await expect(page.getByText('agw_sk_testkey123456789')).toHaveCount(0);
	await legacy.getByRole('button', { name: 'Show full key' }).click();
	await expect(page.getByText('agw_sk_testkey123456789')).toBeVisible();
	await expect(page.getByText('global-example-123456789')).toHaveCount(0);
});

test('warns that API key budgets require the primary database', async ({ page }) => {
	await mockGateway(page);
	await page.goto('/access/api-keys');

	await page.getByRole('button', { name: 'Edit key' }).click();
	await page.getByRole('button', { name: /^Budgets/ }).click();
	const warning = page.locator('.status-banner.warn').filter({ hasText: 'Database required' });
	await expect(warning).toContainText('API key budgets require config.database to be configured.');
});

test('clearing a budget rolling window saves a budget that never resets', async ({ page }) => {
	const gateway = await mockGateway(page);
	await page.goto('/access/api-keys');

	await page.getByRole('button', { name: 'Edit key' }).click();
	await page.getByRole('button', { name: /^Budgets/ }).click();
	await page.getByRole('button', { name: 'Add budget' }).click();
	const budget = page.locator('.api-key-budget-card');
	await budget.getByRole('textbox', { name: 'Name' }).fill('total-spend');
	const rolling = budget.getByRole('textbox', { name: 'Rolling window' });
	await expect(rolling).toHaveValue('30d');
	await rolling.fill('');
	await expect(rolling).toHaveValue('');
	await page.getByRole('button', { name: 'Save key' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs[0] as {
		llm?: {
			policies?: { apiKey?: { keys?: Array<{ budgets?: Array<Record<string, unknown>> }> } };
		};
	};
	const budgets = saved.llm?.policies?.apiKey?.keys?.[0].budgets;
	expect(budgets).toHaveLength(1);
	expect(budgets?.[0]).toMatchObject({ name: 'total-spend' });
	expect(budgets?.[0]).not.toHaveProperty('window');
});

test('removing an earlier budget keeps the later budget row', async ({ page }) => {
	const gateway = await mockGateway(page);
	await page.goto('/access/api-keys');

	await page.getByRole('button', { name: 'Edit key' }).click();
	await page.getByRole('button', { name: /^Budgets/ }).click();
	const cards = page.locator('.api-key-budget-card');
	for (const name of ['first', 'second']) {
		await page.getByRole('button', { name: 'Add budget' }).click();
		await cards.last().getByRole('textbox', { name: 'Name' }).fill(name);
	}
	// Index keys would reuse the first card for the second budget and drop the last card.
	const second = await cards.nth(1).elementHandle();
	await page.getByRole('button', { name: 'Remove budget 1' }).click();
	await expect(cards).toHaveCount(1);
	expect(await second?.evaluate(node => node.isConnected)).toBe(true);
	await expect(cards.getByRole('textbox', { name: 'Name' })).toHaveValue('second');
	await page.getByRole('button', { name: 'Save key' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs[0] as {
		llm?: {
			policies?: { apiKey?: { keys?: Array<{ budgets?: Array<Record<string, unknown>> }> } };
		};
	};
	expect(saved.llm?.policies?.apiKey?.keys?.[0].budgets).toEqual([
		expect.objectContaining({ name: 'second' })
	]);
});

test('shows a banner when the last configuration reload failed', async ({ page }) => {
	await mockGateway(page);
	await page.route('**/api/runtime', route =>
		route.fulfill({
			contentType: 'application/json',
			body: JSON.stringify({
				build: {
					version: 'test',
					gitRevision: 'test',
					rustVersion: 'test',
					buildProfile: 'test',
					buildTarget: 'test'
				},
				ui: { gatewayMode: 'standalone', configStoreMode: 'file' },
				configReload: { synchronized: false, lastError: "invalid CEL expression '('" }
			})
		})
	);
	await page.goto('/');

	const banner = page
		.locator('.status-banner.warn')
		.filter({ hasText: 'Configuration reload failed' });
	await expect(banner).toBeVisible();
	await expect(banner).toContainText('still running the previous configuration');
});

test('LLM playground waits for the listener after applying CORS', async ({ page }) => {
	const config = populatedConfig();
	(config.llm as { policies: { cors?: unknown } }).policies.cors = {
		allowOrigins: ['http://127.0.0.1:19100'],
		allowHeaders: ['Content-Type'],
		allowMethods: ['GET', 'POST']
	};
	const gateway = await mockGateway(page, config);
	let listenerReady = false;
	let probes = 0;
	await page.route('**/v1/models', async route => {
		probes++;
		expect(route.request().method()).toBe('POST');
		expect(route.request().headers().authorization).toBe('Bearer cors-probe');
		if (!listenerReady) return route.abort('failed');
		await route.fulfill({ status: 401, body: 'API key required' });
	});
	await page.goto('/llm/playground');
	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	await page.getByRole('option', { name: /resilient/ }).click();
	await page.getByLabel('User message').fill('ping');
	await page.getByRole('button', { name: 'Apply CORS', exact: true }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeDisabled();
	await expect(page.getByRole('button', { name: 'Apply CORS', exact: true })).toBeVisible();
	await expect.poll(() => probes).toBeGreaterThan(1);
	expect(gateway.chatRequests).toHaveLength(0);
	listenerReady = true;
	await expect(page.getByRole('button', { name: 'Apply CORS', exact: true })).toHaveCount(0);
	await page.getByRole('button', { name: 'Send', exact: true }).click();
	await expect.poll(() => gateway.chatRequests.length).toBe(1);
});

test('LLM playground can retry when the CORS listener stays unavailable', async ({ page }) => {
	const config = populatedConfig();
	(config.llm as { policies: { cors?: unknown } }).policies.cors = undefined;
	await mockGateway(page, config);
	let listenerReady = false;
	await page.route('**/v1/models', async route => {
		if (!listenerReady) return route.abort('failed');
		await route.fulfill({ status: 200, body: '{}' });
	});
	await page.goto('/llm/playground');
	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	await page.getByRole('option', { name: /resilient/ }).click();
	await page.getByLabel('User message').fill('ping');
	const apply = page.getByRole('button', { name: 'Apply CORS', exact: true });
	await apply.click();
	await expect(
		page.getByText('The CORS policy was saved, but the LLM listener is not reachable. Try again.')
	).toBeVisible({ timeout: 15_000 });
	await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeDisabled();
	listenerReady = true;
	await apply.click();
	await expect(apply).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();
});

test('LLM playground sends selected virtual model name', async ({ page }) => {
	const gateway = await mockGateway(page);
	await page.goto('/llm/playground');

	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	await page.getByRole('option', { name: /resilient/ }).click();
	await page.getByLabel('User message').fill('ping');
	await page.getByRole('button', { name: 'Send' }).click();

	await expect(page.locator('.chat-message.assistant .chat-bubble')).toContainText('pong');
	await expect.poll(() => gateway.chatRequests.length).toBe(1);
	expect(gateway.chatRequests[0].model).toBe('resilient');
});

test('MCP playground initializes, lists tools, and calls a tool', async ({ page }) => {
	const gateway = await mockGateway(page);
	await page.goto('/mcp/playground');

	await expect(page.getByRole('textbox', { name: 'Bearer token' })).toHaveCount(0);
	await page.getByRole('combobox', { name: 'Authentication' }).click();
	await page.getByRole('option', { name: 'Bearer token' }).click();
	await page.getByRole('textbox', { name: 'Bearer token' }).fill('mcp-secret');

	await page.getByRole('button', { name: 'Initialize', exact: true }).click();
	await expect(page.getByRole('button', { name: 'Call tool' })).toBeEnabled();
	await expect(
		page.locator('.ant-select').filter({ has: page.getByRole('combobox', { name: 'Tool' }) })
	).toContainText('echo');

	await page.getByLabel('text *').fill('hello');
	await page.getByRole('button', { name: 'Call tool' }).click();

	await expect(
		page.locator('.mcp-text-output').getByText('echo result', { exact: true })
	).toBeVisible();
	await expect
		.poll(() => gateway.mcpRequests.some(request => request.method === 'tools/call'))
		.toBe(true);
	expect(gateway.mcpHeaders.every(headers => headers.authorization === 'Bearer mcp-secret')).toBe(
		true
	);
});

test('MCP playground displays tool execution errors', async ({ page }) => {
	await mockGateway(page);
	await page.route('**/mcp', async route => {
		const body = route.request().postDataJSON() as { method?: string };
		if (body.method !== 'tools/call') {
			await route.fallback();
			return;
		}
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				jsonrpc: '2.0',
				id: 3,
				result: {
					content: [{ type: 'text', text: 'tool failed' }],
					isError: true
				}
			})
		});
	});
	await page.goto('/mcp/playground');

	await page.getByRole('button', { name: 'Initialize', exact: true }).click();
	await page.getByLabel('text *').fill('hello');
	await page.getByRole('button', { name: 'Call tool' }).click();

	const status = page.locator('.mcp-result-status .ant-tag');
	await expect(status).toHaveText('tool error');
	await expect(status).toHaveClass(/ant-tag-error/);
	await expect(page.locator('.mcp-result-card > strong')).toHaveText('Tool error');
	await expect(page.locator('.mcp-text-output')).toHaveText('tool failed');
});

test('MCP playground displays empty tool execution errors', async ({ page }) => {
	await mockGateway(page);
	await page.route('**/mcp', async route => {
		const body = route.request().postDataJSON() as { method?: string };
		if (body.method !== 'tools/call') {
			await route.fallback();
			return;
		}
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				jsonrpc: '2.0',
				id: 3,
				result: { isError: true }
			})
		});
	});
	await page.goto('/mcp/playground');

	await page.getByRole('button', { name: 'Initialize', exact: true }).click();
	await page.getByLabel('text *').fill('hello');
	await page.getByRole('button', { name: 'Call tool' }).click();

	const status = page.locator('.mcp-result-status .ant-tag');
	await expect(status).toHaveText('tool error');
	await expect(status).toHaveClass(/ant-tag-error/);
	const card = page.locator('.mcp-result-card');
	await expect(page.locator('.mcp-result-card > strong')).toHaveText('Tool error');
	await expect(card.locator('.json-block')).toContainText('"isError": true');
});

test('MCP playground uses relative requests when UI shares the gateway', async ({ page }) => {
	const config = sameOriginGatewayConfig();
	config.mcp = { ...(config.mcp as object), policies: { requireAuthentication: ['oidc'] } };
	await mockGateway(page, config);
	await page.route('**/api/runtime', route =>
		route.fulfill({
			json: {
				build: {},
				ui: { gatewayMode: 'standalone', configStoreMode: 'file' },
				config: { mcp: true, endpoints: runtimeEndpoints(config) },
				user: { subject: 'user-1', email: 'alex@example.com', canLogout: true }
			}
		})
	);
	await page.goto('/mcp/playground');
	await expect(
		page.getByText('Signed-in session (alex@example.com)', { exact: true })
	).toBeVisible();
	await expect(page.getByText('Browser access is not allowed')).toHaveCount(0);
	const mcpRequest = page.waitForRequest(request => new URL(request.url()).pathname === '/mcp');
	await page.getByRole('button', { name: 'Initialize', exact: true }).click();

	const pageOrigin = await page.evaluate(() => window.location.origin);
	const requestUrl = new URL((await mcpRequest).url());
	expect(requestUrl.origin).toBe(pageOrigin);
	expect(requestUrl.pathname).toBe('/mcp');
	await expect(page.getByRole('button', { name: 'Reset', exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Configuration', exact: true }).click();
	await page.getByRole('combobox', { name: 'Authentication' }).click();
	await page.getByRole('option', { name: 'No authentication' }).click();
	await expect(page.getByRole('button', { name: 'Initialize', exact: true })).toBeVisible();
});

test('MCP playground without servers keeps the endpoint URL field', async ({ page }) => {
	await mockGateway(page, {
		gateways: { public: { port: 8080 } },
		llm: { models: [], providers: [], virtualModels: [] },
		mcp: { targets: [] },
		ui: {}
	});
	await page.goto('/mcp/playground');

	await expect(page.getByText('No MCP servers yet')).toBeVisible();
	await page.getByText('Advanced', { exact: true }).click();
	await expect(page.getByRole('textbox', { name: 'MCP endpoint URL' })).toBeEditable();
	await expect(page.getByRole('button', { name: 'Initialize', exact: true })).toBeVisible();
});

test('edits top-level MCP policies', async ({ page }) => {
	const gateway = await mockGateway(page, { ...emptyConfig(), mcp: { targets: [], policies: {} } });
	await page.goto('/mcp/policies');

	await page.getByRole('button', { name: /CORS/ }).click();
	await page.getByRole('button', { name: 'Add current origin' }).click();
	await page.getByRole('dialog', { name: 'CORS' }).getByRole('button', { name: 'Save' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs.at(-1) as {
		mcp?: { policies?: { cors?: { allowOrigins?: string[] } } };
	};
	expect(saved.mcp?.policies?.cors?.allowOrigins).toContain('http://127.0.0.1:19100');
});

test('refreshes a reopened policy diff', async ({ page }) => {
	const config = emptyConfig();
	const llm = config.llm as {
		policies: {
			cors: {
				allowHeaders: string[];
				allowMethods: string[];
			};
		};
	};
	llm.policies.cors = {
		allowHeaders: ['authorization', 'content-type'],
		allowMethods: ['GET', 'POST', 'DELETE']
	};
	await mockGateway(page, config);
	await page.route('**/api/runtime', route =>
		route.fulfill({
			status: 200,
			contentType: 'application/json',
			body: JSON.stringify({
				build: {},
				ui: { gatewayMode: 'standalone', configStoreMode: 'file' }
			})
		})
	);
	await page.goto('/llm/policies');

	await page.getByRole('button', { name: /CORS/ }).click();
	await page.getByRole('button', { name: 'PUT', exact: true }).click();
	await page.getByRole('button', { name: 'View diff' }).click();
	await page.locator('.drawer.nested').getByRole('button', { name: 'Close' }).last().click();

	await page.getByRole('button', { name: 'PATCH', exact: true }).click();
	await page.getByRole('button', { name: 'View diff' }).click();

	const diff = page.locator('.drawer.nested');
	await expect(diff.locator('.view-lines').filter({ hasText: 'PATCH' })).toHaveCount(1);
});

test('creates a traffic bind and listener', async ({ page }) => {
	const gateway = await mockGateway(page, emptyConfig());
	await page.goto('/traffic/listeners');

	await page.getByRole('button', { name: 'Add bind' }).first().click();
	await page.getByRole('textbox', { name: 'Port' }).fill('8181');
	await page.getByRole('button', { name: 'Save bind' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	await page.getByRole('button', { name: 'Add listener' }).first().click();
	await page.getByPlaceholder('public-http').fill('public');
	await page.getByRole('textbox', { name: /Hostname/ }).fill('example.test');
	await page.getByRole('button', { name: 'Save listener' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(2);
	const latest = gateway.postedConfigs.at(-1) as {
		binds?: Array<{
			port: number;
			listeners: Array<{ name?: string; routes?: unknown[] }>;
		}>;
	};
	expect(latest.binds?.[0]).toMatchObject({
		port: 8181,
		listeners: [{ name: 'public', routes: [] }]
	});
});

test('creates HTTP and TCP traffic routes', async ({ page }) => {
	const gateway = await mockGateway(page, trafficBaseConfig());
	await page.goto('/traffic/routes');

	await page.getByRole('button', { name: 'Add route' }).first().click();
	await page.getByPlaceholder('api').fill('new-http');
	await page.getByRole('textbox', { name: 'Path' }).fill('/new');
	await page.getByRole('button', { name: 'Save route' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	await page.getByRole('button', { name: 'Add route' }).first().click();
	await page.getByRole('combobox', { name: 'Listener' }).click();
	await page.getByRole('option', { name: /tcp-listener/ }).click();
	await page.getByPlaceholder('api').fill('new-tcp');
	await page.getByRole('button', { name: 'Save route' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(2);
	const latest = gateway.postedConfigs.at(-1) as {
		binds?: Array<{
			listeners: Array<{ routes?: unknown[]; tcpRoutes?: unknown[] }>;
		}>;
	};
	expect(latest.binds?.[0].listeners[0].routes).toHaveLength(1);
	expect(latest.binds?.[1].listeners[0].tcpRoutes).toHaveLength(1);
});

test('edits listener and route policies from traffic drawers', async ({ page }) => {
	const gateway = await mockGateway(page);
	await page.goto('/traffic/listeners');

	await page
		.getByRole('row', { name: /public-http/ })
		.getByRole('button', { name: 'Edit listener' })
		.click();
	await page.getByText('Listener policies').click();
	await page.getByRole('button', { name: /CORS/ }).click();
	await page.getByRole('button', { name: 'Add current origin' }).click();
	await page.locator('.drawer.nested').last().getByRole('button', { name: 'Save' }).click();
	await page
		.locator('.drawer.nested')
		.last()
		.getByRole('button', { name: 'Back', exact: true })
		.click();
	await page.getByRole('button', { name: 'Save listener' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const listenerPolicy = gateway.postedConfigs.at(-1) as {
		binds?: Array<{
			listeners: Array<{ policies?: { cors?: { allowOrigins?: string[] } } }>;
		}>;
	};
	expect(listenerPolicy.binds?.[0].listeners[0].policies?.cors?.allowOrigins).toContain(
		'http://127.0.0.1:19100'
	);

	await page.goto('/traffic/routes');
	await page.getByRole('row', { name: /api/ }).getByRole('button', { name: 'Edit route' }).click();
	await page.getByText('Route policies').click();
	await page.getByRole('button', { name: /CORS/ }).click();
	await page.getByRole('button', { name: 'Add current origin' }).click();
	await page.locator('.drawer.nested').last().getByRole('button', { name: 'Save' }).click();
	await page
		.locator('.drawer.nested')
		.last()
		.getByRole('button', { name: 'Back', exact: true })
		.click();
	await page.getByRole('button', { name: 'Save route' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(2);
	const routePolicy = gateway.postedConfigs.at(-1) as {
		binds?: Array<{
			listeners: Array<{
				routes?: Array<{ policies?: { cors?: { allowOrigins?: string[] } } }>;
			}>;
		}>;
	};
	expect(routePolicy.binds?.[0].listeners[0].routes?.[0].policies?.cors?.allowOrigins).toContain(
		'http://127.0.0.1:19100'
	);
});

test('nested policy drawers go back to the drawer underneath', async ({ page }) => {
	await mockGateway(page);
	await page.goto('/traffic/routes');
	await page.getByRole('row', { name: /api/ }).getByRole('button', { name: 'Edit route' }).click();
	const routeDrawer = page.locator('.drawer:not(.nested)');
	const nested = page.locator('.drawer.nested');

	await page.getByText('Route policies').click();
	await page.getByRole('button', { name: /CORS/ }).click();
	await expect(nested).toHaveCount(1);
	await expect(nested.getByRole('heading', { name: 'CORS' })).toBeVisible();

	// Unsaved edits ask before going back; keeping them stays on the editor.
	await nested.getByRole('textbox').first().fill('http://example.test');
	await nested.getByRole('button', { name: 'Back to policies' }).click();
	await expect(page.getByText('Discard unsaved changes?')).toBeVisible();
	await page.locator('.ant-modal').getByRole('button', { name: 'Cancel' }).click();
	await expect(nested.getByRole('heading', { name: 'CORS' })).toBeVisible();

	await nested.getByRole('button', { name: 'Back to policies' }).click();
	await page.getByRole('button', { name: 'Discard changes' }).click();
	await expect(nested.getByRole('heading', { name: 'Route policies' })).toBeVisible();

	await nested.getByRole('button', { name: 'Back', exact: true }).click();
	await expect(nested).toHaveCount(0);
	await expect(routeDrawer.getByRole('button', { name: 'Save route' })).toBeVisible();

	// The back arrow replaces the close button, and Escape goes back one drawer at a time.
	await page.getByText('Route policies').click();
	await page.getByRole('button', { name: /CORS/ }).click();
	await expect(nested.getByRole('button', { name: 'Close' })).toHaveCount(0);
	await page.keyboard.press('Escape');
	await expect(nested.getByRole('heading', { name: 'Route policies' })).toBeVisible();
	await page.keyboard.press('Escape');
	await expect(nested).toHaveCount(0);
	await expect(routeDrawer.getByRole('button', { name: 'Save route' })).toBeVisible();
});

test('multiple listeners is available again after switching a gateway back to HTTP', async ({
	page
}) => {
	const gateway = await mockGateway(page);
	await page.goto('/traffic/gateways');
	await page.getByRole('button', { name: 'Add gateway' }).first().click();
	const multiple = page.getByRole('checkbox', { name: /Multiple listeners/ });
	const protocol = page.getByRole('combobox', { name: 'Protocol' });

	await protocol.click();
	await page.getByRole('option', { name: 'HTTPS', exact: true }).click();
	await expect(multiple).toBeDisabled();

	await protocol.click();
	await page.getByRole('option', { name: 'HTTP', exact: true }).click();
	await expect(multiple).toBeEnabled();

	// Turning it off again leaves it available, with the protocol field back.
	await multiple.check();
	await multiple.uncheck();
	await expect(multiple).toBeEnabled();
	await expect(protocol).toBeVisible();

	await multiple.check();
	await page.getByRole('button', { name: 'Save gateway' }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs[0] as {
		gateways?: Record<string, { listeners?: unknown[]; protocol?: string | null }>;
	};
	const created = Object.values(saved.gateways ?? {}).find(item => item.listeners?.length);
	expect(created).toBeDefined();
	expect(created?.protocol ?? null).toBeNull();
});

test('multiple listeners is available on a loaded gateway that sets protocol HTTP', async ({
	page
}) => {
	await mockGateway(page, {
		gateways: { legacy: { port: 8080, bindAddress: '127.0.0.1', protocol: 'HTTP' } }
	});
	await page.goto('/traffic/gateways');
	await page.getByRole('button', { name: 'Edit gateway' }).first().click();
	await expect(page.getByRole('checkbox', { name: /Multiple listeners/ })).toBeEnabled();
});

test('adds a route backend in the form editor', async ({ page }) => {
	const gateway = await mockGateway(page);
	await page.goto('/traffic/routes');

	await page.getByRole('row', { name: /api/ }).getByRole('button', { name: 'Edit route' }).click();
	await page.getByRole('button', { name: 'Add backend' }).click();
	await expect(page.getByRole('button', { name: 'Raw' })).toHaveAttribute('aria-pressed', 'false');
	const hosts = page.locator('.route-backend-row').getByRole('textbox', { name: 'Host' });
	await expect(hosts).toHaveCount(2);
	await expect(hosts.nth(1)).toBeVisible();
	await hosts.nth(1).fill('localhost:9001');
	await page.getByRole('button', { name: 'Save route' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs[0] as {
		binds?: Array<{ listeners: Array<{ routes?: Array<{ backends?: unknown[] }> }> }>;
	};
	expect(saved.binds?.[0].listeners[0].routes?.[0].backends).toEqual([
		{ host: 'localhost:9000' },
		{ host: 'localhost:9001' }
	]);
});

test('clearing a route method saves a route that matches any method', async ({ page }) => {
	const config = populatedConfig();
	const binds = config.binds as Array<{
		listeners: Array<{ routes: Array<{ matches: Array<{ method?: string }> }> }>;
	}>;
	binds[0].listeners[0].routes[0].matches[0].method = 'GET';
	const gateway = await mockGateway(page, config);
	await page.goto('/traffic/routes');

	await page.getByRole('row', { name: /api/ }).getByRole('button', { name: 'Edit route' }).click();
	const method = page.getByRole('textbox', { name: 'Method' });
	await expect(method).toHaveValue('GET');
	await method.fill('');
	await expect(method).toHaveValue('');
	await page.getByRole('button', { name: 'Save route' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs[0] as {
		binds?: Array<{
			listeners: Array<{ routes?: Array<{ matches?: Array<Record<string, unknown>> }> }>;
		}>;
	};
	const match = saved.binds?.[0].listeners[0].routes?.[0].matches?.[0];
	expect(match).toEqual({ path: { pathPrefix: '/api' } });
	expect(match).not.toHaveProperty('method');
});

test('removing an earlier route backend keeps the later backend row', async ({ page }) => {
	const gateway = await mockGateway(page);
	await page.goto('/traffic/routes');

	await page.getByRole('row', { name: /api/ }).getByRole('button', { name: 'Edit route' }).click();
	await page.getByRole('button', { name: 'Add backend' }).click();
	const rows = page.locator('.route-backend-row');
	await rows.nth(1).getByRole('textbox', { name: 'Host' }).fill('localhost:9001');
	// Index keys would reuse the first row for the second backend and drop the last row.
	const second = await rows.nth(1).elementHandle();
	await rows.nth(0).getByRole('button', { name: 'Remove backend' }).click();
	await expect(rows).toHaveCount(1);
	expect(await second?.evaluate(node => node.isConnected)).toBe(true);
	await expect(rows.getByRole('textbox', { name: 'Host' })).toHaveValue('localhost:9001');
	await page.getByRole('button', { name: 'Save route' }).click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs[0] as {
		binds?: Array<{ listeners: Array<{ routes?: Array<{ backends?: unknown[] }> }> }>;
	};
	expect(saved.binds?.[0].listeners[0].routes?.[0].backends).toEqual([{ host: 'localhost:9001' }]);
});

test('removing an earlier authorization rule keeps the later rule cards', async ({ page }) => {
	const config = populatedConfig();
	(config.llm as { policies: Record<string, unknown> }).policies.authorization = {
		rules: [{ allow: 'first' }, { deny: 'second' }, { allow: 'third' }]
	};
	const gateway = await mockGateway(page, config);
	await page.goto('/llm/policies#authorization');

	const cards = page.locator('.authz-rule-card');
	await expect(cards).toHaveCount(3);
	// Index keys would reuse the earlier cards for the later rules and drop the last card.
	const third = await cards.nth(2).elementHandle();
	await cards.nth(0).getByRole('button', { name: 'Delete' }).click();
	await expect(cards).toHaveCount(2);
	expect(await third?.evaluate(node => node.isConnected)).toBe(true);
	await expect(cards.locator('code')).toHaveText(['second', 'third']);
	await page
		.getByRole('dialog', { name: 'Authorization' })
		.getByRole('button', { name: 'Save' })
		.click();

	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	const saved = gateway.postedConfigs[0] as {
		llm?: { policies?: { authorization?: unknown } };
	};
	expect(saved.llm?.policies?.authorization).toEqual({
		rules: [{ deny: 'second' }, { allow: 'third' }]
	});
});

test('Playground shows Claude subscription key warning', async ({ page }) => {
	await mockGateway(page, configWithClaudeSubscriptionKey());
	await page.goto('/llm/playground');

	await page.getByRole('combobox', { name: 'Model', exact: true }).click();
	await page.getByRole('option', { name: /claude-sub/ }).click();

	await expect(page.getByText('Claude subscription key detected')).toBeVisible();
	await expect(page.getByText('sk-ant-oat')).toBeVisible();
});

function emptyConfigWithModels() {
	const config = populatedConfig();
	const llm = config.llm as { virtualModels?: unknown[] };
	llm.virtualModels = [];
	return config;
}

function trafficBaseConfig() {
	const config = emptyConfig();
	config.binds = [
		{
			port: 8080,
			listeners: [{ name: 'http-listener', protocol: 'HTTP', routes: [] }]
		},
		{
			port: 9090,
			listeners: [{ name: 'tcp-listener', protocol: 'TCP', tcpRoutes: [] }]
		}
	];
	return config;
}

for (const canLogout of [true, false]) {
	test(`account menu shows the signed-in user (canLogout=${canLogout})`, async ({ page }) => {
		await mockGateway(page);
		await page.route('**/api/runtime', route =>
			route.fulfill({
				json: {
					build: {},
					ui: { gatewayMode: 'standalone', configStoreMode: 'file' },
					user: { subject: 'user-1', name: 'Alex Rivera', email: 'alex@example.com', canLogout }
				}
			})
		);
		await page.route('**/api/auth/logout', route =>
			route.fulfill({
				contentType: 'text/html',
				body: '<h1>Signed out</h1>'
			})
		);
		await page.goto('/');
		const account = page.getByRole('button', { name: 'Account: Alex Rivera' });
		await expect(account).toBeVisible();
		await expect(account.locator('.user-avatar')).toHaveText('AR');
		await expect(page.getByRole('button', { name: 'Sign out', exact: true })).toHaveCount(0);
		await account.click();
		await expect(page.getByRole('region', { name: 'Your account' })).toContainText(
			'alex@example.com'
		);
		if (!canLogout) {
			await expect(page.getByRole('button', { name: 'Sign out', exact: true })).toHaveCount(0);
			return;
		}
		await page.getByRole('button', { name: 'Sign out', exact: true }).focus();
		await page.keyboard.press('Escape');
		await expect(account).toBeFocused();
		await expect(account).toHaveAttribute('aria-expanded', 'false');
		await page.setViewportSize({ width: 390, height: 844 });
		await account.click();
		const logout = page.waitForRequest('**/api/auth/logout');
		await page.getByRole('button', { name: 'Sign out', exact: true }).click();
		expect((await logout).method()).toBe('POST');
		await expect(page.getByRole('heading', { name: 'Signed out' })).toBeVisible();
	});
}

test('login loads without protected API requests and preserves the return destination', async ({
	page
}) => {
	const apiRequests: string[] = [];
	page.on('request', request => {
		if (/^\/(api\/|config_dump)/.test(new URL(request.url()).pathname)) {
			apiRequests.push(request.url());
		}
	});
	await page.goto('/login?returnTo=%2Fui%2Fllm%2Fmodels%3Ftab%3Dall');
	await expect(page.getByRole('heading', { name: 'Sign in', exact: true })).toBeVisible();
	await expect(
		page.getByRole('img', { name: 'agentgateway' }).filter({ visible: true })
	).toBeVisible();
	await expect(page.getByRole('navigation')).toHaveCount(0);
	await page.evaluate(() => document.fonts.ready);
	expect(apiRequests).toEqual([]);

	await page.route('**/api/auth/login?*', route => route.fulfill({ body: 'OAuth started' }));
	await page.getByRole('link', { name: 'Sign in with SSO' }).click();
	await expect(page).toHaveURL(/\/api\/auth\/login\?returnTo=%2Fui%2Fllm%2Fmodels%3Ftab%3Dall$/);
	await expect(page.getByText('OAuth started')).toBeVisible();
});

test('group by collapses extra values into a +n tag without clipping', async ({ page }) => {
	await mockGateway(page);
	const summary = page.waitForResponse('**/api/logs/analytics/summary');
	await page.goto('/llm/analytics');
	await summary;
	const field = page.locator('.multi-check', { hasText: 'Group by' });
	await field.getByRole('combobox').click();
	const labels = ['Model', 'User', 'Group', 'Provider', 'User agent'];
	for (const label of labels) await page.getByRole('option', { name: label, exact: true }).click();
	await page.keyboard.press('Escape');

	const rest = field.locator('.ant-select-content-item-rest');
	const tags = field.locator(
		'.ant-select-content-item:not([aria-hidden]):not(.ant-select-content-item-rest) .ant-select-selection-item-content'
	);
	await expect(rest).toHaveText(/^\+\d+$/);
	await expect
		.poll(async () => (await tags.count()) + Number((await rest.innerText()).slice(1)))
		.toBe(labels.length);
	expect(
		await tags.evaluateAll(nodes => nodes.every(node => node.scrollWidth <= node.clientWidth))
	).toBe(true);
	await expect(rest.locator('[title]')).toHaveAttribute(
		'title',
		labels.slice(await tags.count()).join(', ')
	);
});

test('multiselect popup fits long options inside the filter row', async ({ page }) => {
	const longModel = 'anthropic/claude-sonnet-4-5-20250929-long-deployment-name';
	const longProvider = 'azure-openai-eastus2-production-deployment-pool';
	const tooLong = `${'very-long-model-name-'.repeat(20)}end`;
	await mockGateway(page);
	await page.route('**/api/logs/analytics/summary', route =>
		route.fulfill({
			json: {
				timeRange: { from: '2025-01-01T00:00:00Z', to: '2025-01-01T01:00:00Z' },
				bucketSeconds: 900,
				buckets: [],
				groups: [],
				filterOptions: {
					requestModel: ['gpt-4o', longModel, tooLong],
					provider: ['openai', longProvider]
				}
			}
		})
	);
	const summary = page.waitForResponse('**/api/logs/analytics/summary');
	await page.goto('/llm/analytics');
	await summary;
	const row = page.locator('.analytics-controls-left');
	await expect(row.locator('.multi-check')).toHaveCount(6);
	const rowBox = await row.boundingBox();
	if (!rowBox) throw new Error('filter row is not visible');
	const popup = page.locator('.ant-select-dropdown:visible');

	// A long provider reads in full, even from a field near the row's right edge.
	await row.getByRole('combobox', { name: 'Providers' }).click();
	const provider = popup.getByRole('option', { name: longProvider });
	await expect(provider).toBeVisible();
	expect(
		await provider
			.locator('.ant-select-item-option-content')
			.evaluate(node => node.scrollWidth <= node.clientWidth)
	).toBe(true);
	const providerBox = await popup.boundingBox();
	if (!providerBox) throw new Error('popup is not visible');
	expect(providerBox.x + providerBox.width).toBeLessThanOrEqual(rowBox.x + rowBox.width + 1);
	await page.keyboard.press('Escape');
	await expect(popup).toHaveCount(0);

	// A name wider than the row is capped at the row, and hovering still gives it in full.
	await row.getByRole('combobox', { name: 'Models' }).click();
	await expect(popup.getByRole('option', { name: tooLong })).toHaveAttribute('title', tooLong);
	expect((await popup.boundingBox())?.width).toBeLessThanOrEqual(rowBox.width + 1);
});

async function injectBaseElement(page: Page, href = '/') {
	await page.route('**/*', async route => {
		if (route.request().resourceType() !== 'document') {
			await route.fallback();
			return;
		}
		const response = await route.fetch();
		const contentType = response.headers()['content-type'] ?? '';
		if (!contentType.includes('text/html')) {
			await route.fulfill({ response });
			return;
		}
		const body = (await response.text()).replace('<head>', `<head><base href="${href}">`);
		await route.fulfill({ response, body });
	});
}

test('costs and logs hash navigation stays on the current route when a base element is present', async ({
	page
}) => {
	await mockGateway(page);
	await page.route('**/api/costs/catalog', route =>
		route.fulfill({
			json: {
				metadata: { generatedAt: '2026-12-18T00:00:00Z' },
				providers: {
					openai: {
						models: {
							'gpt-4o': {
								rates: { input: '2.5', output: '10' }
							}
						}
					}
				}
			}
		})
	);
	await injectBaseElement(page);

	await page.goto('/llm/costs');
	await expect(page.getByRole('heading', { name: 'LLM Costs', exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Add custom cost' }).click();
	await expect(page).toHaveURL(/\/llm\/costs#add$/);
	await expect(page.getByRole('dialog')).toContainText('Add custom cost');
	await page.getByRole('button', { name: 'Close' }).click();
	await expect(page).toHaveURL(/\/llm\/costs$/);

	await page.getByRole('button', { name: 'Pricing for openai/gpt-4o' }).click();
	await expect(page).toHaveURL(/\/llm\/costs#provider=openai&model=gpt-4o$/);
	await expect(page.getByRole('dialog')).toContainText('Model pricing');

	await page.goto('/llm/logs?log=log-1');
	await page.getByRole('button', { name: 'Step 4: Tool call: lookup' }).click();
	const jumpLink = page.getByRole('link', { name: 'Jump to conversation' });
	await expect(jumpLink).toHaveAttribute('href', '/llm/logs?log=log-1#conversation-step-4');
	await jumpLink.click();
	await expect(page).toHaveURL(/\/llm\/logs\?log=log-1#conversation-step-4$/);
	await expect(page.locator('#conversation-step-4')).toBeInViewport();
});

async function editRawPolicy(page: Page, value: string) {
	const drawer = page.getByRole('dialog');
	await drawer.locator('.monaco-editor .view-lines').first().click();
	await page.keyboard.press('Control+a');
	await page.keyboard.press('Backspace');
	await page.keyboard.insertText(value);
	await expect(drawer.locator('.status-banner.bad')).toHaveCount(0);
}

test('warns about overlapping gateway and LLM API keys while editing the policy', async ({
	page
}) => {
	const config = sameOriginGatewayConfig();
	config.apiKeys = [{ key: 'global-example-123456789' }];
	config.gateways = { public: { port: 8080, apiKey: { mode: 'strict' } } };
	const llm = config.llm as { policies: Record<string, unknown> };
	llm.policies = {
		apiKey: { mode: 'strict', location: { header: { name: 'authorization', prefix: 'Bearer ' } } }
	};
	await mockGateway(page, config);
	await page.goto('/access/authentication');
	const card = page.locator('#apiKey');
	await expect(card).toContainText('Duplicate policy');
	const detail = card.locator('.status-banner.warn');
	await expect(detail).toContainText('LLM also configures API key');
	await detail.getByRole('link', { name: 'LLM policies' }).click();
	await expect(page).toHaveURL(/\/llm\/policies#apiKey$/);

	const title = 'API key is already configured on the gateway';
	const banner = page.locator('.page-stack .status-banner.warn').filter({ hasText: title });
	await expect(banner).toContainText('Require authentication before removing');
	const drawer = page.getByRole('dialog');
	const warning = drawer.locator('.status-banner.warn').filter({ hasText: title });
	await expect(warning).toContainText('may reject');
	const header = drawer.getByPlaceholder('authorization', { exact: true });
	await header.fill('X-Route');
	await expect(warning).toHaveCount(0);
	await header.fill('Authorization');
	await expect(warning).toBeVisible();
	await drawer.getByText('Optional', { exact: true }).click();
	await expect(warning).toContainText('skips the check');
	await drawer.getByRole('button', { name: 'Raw', exact: true }).click();
	await expect(warning).toContainText('skips the check');
	await editRawPolicy(page, 'location: {header: {name: x-custom}}');
	await expect(warning).toHaveCount(0);
	await editRawPolicy(page, 'mode: strict');
	await expect(warning).toContainText('may reject');
});

test('warns about a new API key policy before saving it', async ({ page }) => {
	const config = sameOriginGatewayConfig();
	config.apiKeys = [{ key: 'global-example-123456789' }];
	config.gateways = { public: { port: 8080, apiKey: { mode: 'permissive' } } };
	(config.llm as { policies: Record<string, unknown> }).policies = {
		requireAuthentication: ['apiKey']
	};
	await mockGateway(page, config);
	await page.goto('/llm/policies');
	const apiKeys = page.getByRole('button', { name: /^API keys/ });
	await expect(apiKeys).toBeVisible();
	const warning = page
		.locator('.status-banner.warn')
		.filter({ hasText: 'API key is already configured on the gateway' });
	await expect(warning).toHaveCount(0);
	await apiKeys.click();
	await expect(warning).toBeVisible();
});

test('rechecks token preservation while editing the gateway JWT policy', async ({ page }) => {
	const config = sameOriginGatewayConfig();
	const jwt = {
		issuer: 'https://issuer.example.com',
		jwks: { url: 'https://issuer.example.com/keys' }
	};
	config.gateways = { public: { port: 8080, jwtAuth: { ...jwt, mode: 'permissive' } } };
	(config.llm as { policies: Record<string, unknown> }).policies = {
		jwtAuth: { ...jwt, audiences: ['llm'], mode: 'strict' }
	};
	await mockGateway(page, config);
	await page.goto('/access/authentication');
	const jwtCard = page.locator('#jwtAuth');
	await expect(jwtCard).toContainText('preserveToken');
	await jwtCard.getByRole('button', { name: 'Edit', exact: true }).click();
	const drawer = page.getByRole('dialog');
	const warning = drawer.locator('.status-banner.warn').filter({ hasText: 'preserveToken' });
	await expect(warning).toContainText('LLM also configures JWT');
	await expect(warning).not.toContainText('Require authentication');
	await drawer.getByRole('button', { name: 'Raw', exact: true }).click();
	await editRawPolicy(page, JSON.stringify({ ...jwt, mode: 'permissive', preserveToken: true }));
	await expect(warning).toHaveCount(0);
	await editRawPolicy(page, JSON.stringify({ ...jwt, mode: 'permissive' }));
	await expect(warning).toBeVisible();
});
