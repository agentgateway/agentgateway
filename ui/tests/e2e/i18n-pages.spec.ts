import { expect, test } from '@playwright/test';

import { emptyConfig, mockGateway, mockXdsGateway, xdsDump, xdsDumpModels } from '../fixtures';

const zhPages = [
	['/', '网关概览'],
	['/llm/models', 'LLM 模型'],
	['/llm/providers', 'LLM 提供商'],
	['/llm/policies', 'LLM 策略'],
	['/llm/guardrails', 'LLM 安全护栏'],
	['/llm/costs', 'LLM 成本'],
	['/llm/logs', '日志'],
	['/llm/analytics', '分析'],
	['/llm/keys', '虚拟 API 密钥'],
	['/llm/playground', 'LLM 调试台'],
	['/llm/client-setup', '客户端配置'],
	['/mcp/servers', 'MCP 服务器'],
	['/mcp/policies', 'MCP 策略'],
	['/mcp/playground', 'MCP 调试台'],
	['/traffic/gateways', '流量网关'],
	['/traffic/listeners', '流量监听器'],
	['/traffic/routes', '流量路由'],
	['/cel', 'CEL 调试台'],
	['/settings/ui', 'UI'],
	['/settings/observability', '可观测性'],
	['/raw-config', '原始配置']
] as const;

const leakedKeyPattern =
	/\b(?:common|language|dateRange|drawer|schema|shell|nav|errors|components|home|getStarted|login|models|llmOps|mcpTraffic|policies|tools)\.[a-z][A-Za-z0-9.]+\b/;

const forbiddenZhTerms = ['防护规则', '演练场', '速率限制', '法学硕士', '网关转储', '拨号目标'];

test('all core pages render cleanly in zh-CN with glossary-aligned copy and no key leaks', async ({
	page
}) => {
	await mockGateway(page);
	await page.goto('/?lang=zh-CN');
	await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');

	for (const [path, heading] of zhPages) {
		await page.goto(`${path}?lang=zh-CN`);
		await expect(page.getByRole('heading', { name: heading, exact: true })).toBeVisible();
		const text = (await page.locator('.content').innerText()) ?? '';
		expect(text, `Leaked i18n key on ${path}`).not.toMatch(leakedKeyPattern);
		for (const term of forbiddenZhTerms) {
			expect(text, `Forbidden term "${term}" on ${path}`).not.toContain(term);
		}
	}
});

test('topbar language switcher updates UI live and preserves URL/html lang state', async ({
	page
}) => {
	await mockGateway(page);
	await page.goto('/llm/models?lang=en');
	await expect(page.locator('html')).toHaveAttribute('lang', 'en');
	await expect(page.getByRole('heading', { name: 'LLM Models', exact: true })).toBeVisible();

	await page.getByRole('combobox', { name: 'Select language', exact: true }).click();
	await page.getByRole('option', { name: '简体中文', exact: true }).click();

	await expect(page.locator('html')).toHaveAttribute('lang', 'zh-CN');
	await expect(page).toHaveURL(/lang=zh-CN/);
	await expect(page.getByRole('heading', { name: 'LLM 模型', exact: true })).toBeVisible();
	await expect(page.locator('.nav-list')).toContainText('安全护栏');
	await expect(page.locator('.nav-list')).toContainText('对话调试台');
	await expect(page.locator('.nav-list')).toContainText('CEL 调试台');

	await page.getByRole('combobox', { name: '选择语言', exact: true }).click();
	await page.getByRole('option', { name: 'English', exact: true }).click();

	await expect(page.locator('html')).toHaveAttribute('lang', 'en');
	await expect(page).toHaveURL(/lang=en/);
	await expect(page.getByRole('heading', { name: 'LLM Models', exact: true })).toBeVisible();
});

test('Goose client setup renders named placeholders in correct order in both en and zh-CN', async ({
	page
}) => {
	await mockGateway(page);
	await page.goto('/llm/client-setup?lang=en');
	await page.getByRole('combobox', { name: 'Integration', exact: true }).click();
	await page.getByRole('option', { name: 'Goose', exact: true }).click();
	await expect(page.locator('.content')).toContainText('set GOOSE_MODEL in config.yaml');

	await page.getByRole('combobox', { name: 'Select language', exact: true }).click();
	await page.getByRole('option', { name: '简体中文', exact: true }).click();
	await expect(page.locator('.content')).toContainText('请在 config.yaml 中设置 GOOSE_MODEL');
});

for (const language of ['en', 'zh-CN'] as const) {
	test(`model deletion localizes known YAML round-trip error and updates on language switch (${language})`, async ({
		page
	}) => {
		const english = 'edited YAML does not round-trip to the requested value';
		const localized = '修改后的 YAML 重新解析后，与请求中的配置值不一致。';
		const chinese = language === 'zh-CN';
		const gateway = await mockGateway(page);
		await page.route('**/api/config/resources/llm.model/**', async route => {
			if (route.request().method() !== 'DELETE') {
				await route.fallback();
				return;
			}
			await route.fulfill({
				status: 400,
				contentType: 'text/plain',
				body: english
			});
		});

		await page.goto(`/llm/models?lang=${language}`);
		await page
			.getByRole('row')
			.filter({ has: page.getByText('openai/*', { exact: true }) })
			.getByRole('button', { name: chinese ? '删除模型' : 'Delete model', exact: true })
			.click();
		await page
			.getByRole('dialog')
			.getByRole('button', { name: chinese ? '删除模型' : 'Delete model', exact: true })
			.click();

		const banner = page.locator('.status-banner.bad');
		await expect(banner).toContainText(chinese ? '保存失败' : 'Save failed');
		await expect(banner).toContainText(chinese ? localized : english);
		if (chinese) await expect(banner).not.toContainText(english);
		expect(gateway.postedConfigs).toEqual([]);

		await page
			.getByRole('dialog')
			.getByRole('button', { name: chinese ? '取消' : 'Cancel', exact: true })
			.click();
		await page
			.getByRole('combobox', { name: chinese ? '选择语言' : 'Select language', exact: true })
			.click();
		await page.getByRole('option', { name: chinese ? 'English' : '简体中文', exact: true }).click();
		await expect(banner).toContainText(chinese ? english : localized);
	});

	test(`virtual model deletion preserves unknown backend errors verbatim (${language})`, async ({
		page
	}) => {
		const chinese = language === 'zh-CN';
		const message = 'validation failed for custom-model: /llm/virtualModels/0';
		const gateway = await mockGateway(page);
		await page.route('**/api/config/resources/llm.virtualModel/**', async route => {
			if (route.request().method() !== 'DELETE') {
				await route.fallback();
				return;
			}
			await route.fulfill({ status: 400, contentType: 'text/plain', body: message });
		});

		await page.goto(`/llm/models?lang=${language}`);
		await page
			.getByRole('row')
			.filter({ has: page.getByText('resilient', { exact: true }) })
			.getByRole('button', { name: chinese ? '删除模型' : 'Delete model', exact: true })
			.click();
		await page
			.getByRole('dialog')
			.getByRole('button', {
				name: chinese ? '删除虚拟模型' : 'Delete virtual model',
				exact: true
			})
			.click();

		const banner = page.locator('.status-banner.bad');
		await expect(banner).toContainText(chinese ? '保存失败' : 'Save failed');
		await expect(banner).toContainText(message);
		expect(gateway.postedConfigs).toEqual([]);
	});
}

test('JSON Pointer schema tooltips render localized descriptions for custom provider baseUrl and Webhook guardrails', async ({
	page
}) => {
	const config = emptyConfig();
	const llm = config.llm as { models: unknown[] };
	llm.models = [
		{
			name: 'custom-help',
			provider: { custom: { formats: [{ type: 'completions' }] } },
			params: { baseUrl: 'https://api.openai.com/v1' }
		}
	];
	await mockGateway(page, config);

	await page.goto('/llm/models?lang=zh-CN');
	await page.getByRole('button', { name: '编辑模型', exact: true }).click();
	const baseUrlHelp = page.getByRole('dialog').locator('.help-icon[aria-label*="上游基础路径"]');
	await expect(baseUrlHelp).toBeVisible();
	await baseUrlHelp.hover();
	await expect(page.getByRole('tooltip')).toContainText('/v1/chat/completions');

	await page.goto('/llm/guardrails?lang=zh-CN');
	await page.getByRole('button', { name: '添加护栏', exact: true }).first().click();
	await page.getByRole('combobox', { name: '护栏类型', exact: true }).click();
	await page.getByRole('option', { name: /^Webhook/ }).click();
	const drawer = page.getByRole('dialog');
	const webhookTargetHelp = drawer.locator('.help-icon[aria-label*="backendTLS"]');
	await expect(webhookTargetHelp).toBeVisible();
	await webhookTargetHelp.hover();
	await expect(page.getByRole('tooltip')).toContainText('护栏 Webhook');
});

test('XDS dump mode uses 配置快照 terminology in zh-CN without literal 转储', async ({ page }) => {
	await mockXdsGateway(page, xdsDump(xdsDumpModels()));
	await page.goto('/llm/models?lang=zh-CN');
	await expect(page.getByRole('heading', { name: 'LLM 模型', exact: true })).toBeVisible();
	const content = await page.locator('.content').innerText();
	expect(content).toContain('配置快照');
	expect(content).not.toContain('转储');

	await page.goto('/traffic/policies?lang=zh-CN');
	const policiesText = await page.locator('.content').innerText();
	expect(policiesText).toContain('配置快照');
	expect(policiesText).not.toContain('转储');
});
