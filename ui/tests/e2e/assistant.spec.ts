import { expect, type Page, test } from '@playwright/test';

import {
	emptyConfig,
	json,
	mockGateway,
	mockXdsGateway,
	populatedConfig,
	type TestConfig,
	unconfiguredConfig
} from '../fixtures';

function guide(page: Page) {
	return {
		launcher: page.getByRole('button', { name: 'Guide', exact: true }),
		panel: page.getByRole('dialog', { name: 'Guide' }),
		lastReply: page.getByRole('dialog', { name: 'Guide' }).locator('.assistant-reply').last(),
		input: page.getByRole('textbox', { name: 'Message' })
	};
}

async function ask(page: Page, text: string) {
	const { input } = guide(page);
	await input.fill(text);
	await input.press('Enter');
}

function withoutKeys(): TestConfig {
	const config = populatedConfig();
	const llm = config.llm as { policies: { apiKey: { keys: unknown[] } } };
	llm.policies.apiKey.keys = [];
	return config;
}

test('a blank gateway offers the three areas', async ({ page }) => {
	await mockGateway(page, unconfiguredConfig());
	await page.goto('/');
	const { launcher, panel, lastReply } = guide(page);

	await launcher.click();
	await expect(launcher).toHaveAttribute('aria-expanded', 'true');
	await expect(panel).toContainText('Nothing is set up yet.');
	await panel.getByRole('button', { name: 'I want to call AI models' }).click();

	await expect(lastReply).toContainText('Switch on the LLM area first.');
	await expect(lastReply.getByRole('link', { name: 'Set up LLM' })).toHaveAttribute(
		'href',
		/\/llm\/get-started$/
	);
});

test('a link opens the real page and the panel stays open', async ({ page }) => {
	await mockGateway(page, emptyConfig());
	await page.goto('/');
	const { launcher, panel, lastReply } = guide(page);

	await launcher.click();
	await expect(panel).toContainText('LLM is on, but you have no models yet.');
	await panel.locator('.assistant-chip', { hasText: 'Add a model' }).click();
	const link = lastReply.locator('.next-steps').getByRole('link', { name: 'Add a model' });
	await expect(link).toHaveAttribute('href', /\/llm\/models#add=model$/);

	await link.click();
	const drawer = page.getByRole('dialog', { name: 'Add model' });
	await expect(drawer).toBeVisible();
	await page.keyboard.press('Escape');
	await expect(drawer).toBeHidden();
	await expect(panel).toBeVisible();
});

test('the checklist ticks when a model is saved', async ({ page }) => {
	const config = emptyConfig();
	(config.llm as { providers: unknown[] }).providers = [
		{ name: 'openai-shared', provider: 'openai', params: { apiKey: '$OPENAI_API_KEY' } }
	];
	const gateway = await mockGateway(page, config);
	gateway.useEmptyLogs();
	await page.goto('/llm/models');
	const { launcher, panel } = guide(page);

	await launcher.click();
	const modelRow = panel.locator('.assistant-checklist li', { hasText: 'Add a model' });
	await expect(modelRow).not.toHaveClass(/done/);
	await expect(panel.locator('.assistant-chip').first()).toHaveText('Add a model');
	const messages = await panel.locator('.assistant-reply').count();

	await page.goto('/llm/models#add=model');
	await page.locator('.provider-tile', { hasText: 'openai-shared' }).click();
	await page.getByRole('button', { name: 'Continue' }).click();
	await page
		.locator('label')
		.filter({ has: page.getByRole('radio', { name: 'Custom', exact: true }) })
		.click();
	await page.getByLabel('Incoming model match').fill('fast');
	await page.getByRole('button', { name: 'Save model' }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);

	await expect(modelRow).toHaveClass(/done/);
	await expect(panel.locator('.assistant-reply')).toHaveCount(messages);
	await expect(panel.locator('.assistant-chip').first()).toHaveText('Send a test message');
});

test('what to do next reads the live setup', async ({ page }) => {
	await mockGateway(page, withoutKeys());
	await page.goto('/');
	const { launcher, lastReply } = guide(page);

	await launcher.click();
	await ask(page, 'What should I do next?');
	await expect(lastReply).toContainText('You have 4 models but no keys.');
	await expect(lastReply.getByRole('link', { name: 'Virtual API Keys' }).first()).toHaveAttribute(
		'href',
		/\/llm\/keys$/
	);
});

test('typed questions find answers or fall back', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	await page.goto('/');
	const { launcher, panel, lastReply } = guide(page);

	await launcher.click();
	await ask(page, 'why is my request 401');
	await expect(panel.locator('.assistant-user').last()).toHaveText('why is my request 401');
	await expect(lastReply).toContainText('Your gateway checks a key when one is sent.');

	await ask(page, 'creat a key');
	await expect(lastReply).toContainText('You have 1 key.');

	await ask(page, 'asdf qwer');
	await expect(lastReply).toContainText("I don't have an answer for that yet.");
	await expect(panel.locator('.assistant-chip', { hasText: 'Browse topics' })).toBeVisible();
});

test('strict mode with no keys warns that every request fails', async ({ page }) => {
	const config = withoutKeys();
	(config.llm as { policies: { apiKey: { mode: string } } }).policies.apiKey.mode = 'strict';
	await mockGateway(page, config);
	await page.goto('/');
	const { launcher, lastReply } = guide(page);

	await launcher.click();
	await ask(page, 'Require a key');
	await expect(lastReply.locator('.assistant-card.warn')).toContainText(
		'Every request gets a 401 until you create a key.'
	);
	await expect(lastReply.locator('.assistant-card.ok')).toHaveCount(0);
	await expect(lastReply.getByRole('link', { name: 'Virtual API Keys' }).first()).toHaveAttribute(
		'href',
		/\/llm\/keys$/
	);
});

for (const width of [1280, 600]) {
	test(`the diagram never starts a line with an arrow at ${width}px`, async ({ page }) => {
		await page.setViewportSize({ width, height: 800 });
		await mockGateway(page, populatedConfig());
		await page.goto('/');
		const { launcher, lastReply } = guide(page);

		await launcher.click();
		await ask(page, 'What is a virtual API key?');
		const steps = lastReply.locator('.assistant-diagram li');
		await expect(steps).toHaveCount(4);
		// Each arrow sits on the same line as the node before it.
		for (const step of await steps.all()) {
			const arrow = step.locator('.assistant-diagram-arrow');
			if (!(await arrow.count())) continue;
			const [node, mark] = await Promise.all([
				step.locator('.assistant-diagram-node').boundingBox(),
				arrow.boundingBox()
			]);
			const middle = (mark?.y ?? 0) + (mark?.height ?? 0) / 2;
			expect(middle).toBeGreaterThan(node?.y ?? 0);
			expect(middle).toBeLessThan((node?.y ?? 0) + (node?.height ?? 0));
			expect(mark?.x ?? 0).toBeGreaterThan(node?.x ?? 0);
		}
	});
}

test('no logs points at the log database', async ({ page }) => {
	const config = populatedConfig();
	delete config.config;
	await mockGateway(page, config);
	await page.goto('/');
	const { launcher, lastReply } = guide(page);

	await launcher.click();
	await ask(page, 'no logs');
	await expect(lastReply.locator('.assistant-card.warn')).toContainText('Logs are off.');
	await expect(lastReply.getByRole('link', { name: 'Raw Configuration' })).toHaveAttribute(
		'href',
		/\/raw-config$/
	);
});

test('page help describes the current page', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	await page.goto('/mcp/servers');
	const { launcher, panel, lastReply } = guide(page);

	await launcher.click();
	await panel.locator('.assistant-chip', { hasText: 'What does this page do?' }).click();
	await expect(lastReply).toHaveText(
		'MCP Servers lists the tool servers behind your gateway. You have 1 server.'
	);
});

test('the chat survives a reload until start over', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	await page.goto('/');
	const { launcher, panel } = guide(page);
	const userMessages = panel.locator('.assistant-user');

	await launcher.click();
	await ask(page, 'add a model');
	await ask(page, 'what is mcp');
	await expect(userMessages).toHaveText(['add a model', 'what is mcp']);

	await page.reload();
	await expect(panel).toBeVisible();
	await expect(userMessages).toHaveText(['add a model', 'what is mcp']);

	await panel.getByRole('button', { name: 'Start over' }).click();
	await expect(userMessages).toHaveCount(0);
	await expect(panel).toContainText("Here's where your setup stands.");
	await expect(guide(page).input).toBeFocused();

	await page.reload();
	await expect(panel).toContainText("Here's where your setup stands.");
	await expect(userMessages).toHaveCount(0);
});

test('the keyboard opens and closes the panel', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	await page.goto('/');
	const { launcher, panel, input } = guide(page);
	await expect(launcher).toBeVisible();

	await page.keyboard.press('Control+/');
	await expect(panel).toBeVisible();
	await expect(input).toBeFocused();
	await page.keyboard.press('Escape');
	await expect(panel).toBeHidden();
	await expect(launcher).toBeFocused();

	await page.goto('/raw-config');
	const firstLine = page.locator('.monaco-editor .view-line').first();
	await firstLine.click();
	await expect(page.locator('.monaco-editor :focus')).toHaveCount(1);
	await page.keyboard.press('ControlOrMeta+/');
	// Typing still reaches the editor, so the shortcut left focus there.
	await page.keyboard.type('zq');
	await expect(firstLine).toContainText('zq');
	await expect(launcher).toHaveAttribute('aria-expanded', 'false');
	await expect(panel).toBeHidden();
});

test('a wide window keeps page actions clear of the open panel', async ({ page }) => {
	await page.setViewportSize({ width: 1920, height: 1080 });
	await mockGateway(page, populatedConfig());
	await page.goto('/llm/models');
	const { launcher, panel } = guide(page);

	await launcher.click();
	await expect(panel).toBeVisible();
	const action = page.locator('.page-actions .ant-btn-primary').first();
	await expect(action).toBeVisible();
	const onTop = await action.evaluate(button => {
		const box = button.getBoundingClientRect();
		const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
		return button.contains(hit);
	});
	expect(onTop).toBe(true);
});

test('a narrow window shows the panel as a full-width sheet', async ({ page }) => {
	await page.setViewportSize({ width: 600, height: 800 });
	await mockGateway(page, populatedConfig());
	await page.goto('/');
	const { launcher, panel } = guide(page);

	await launcher.click();
	await expect(panel).toBeVisible();
	const box = await panel.boundingBox();
	expect(box?.x).toBe(0);
	expect(box?.width).toBe(600);
	await expect(launcher).toBeInViewport();
});

// WCAG contrast of two computed colours, measured in the page.
async function contrastPairs(page: Page) {
	return page.evaluate(() => {
		const probe = document.createElement('span');
		document.querySelector('.assistant-panel')?.append(probe);
		const rgb = (value: string) => {
			probe.style.color = `var(${value})`;
			const parts = getComputedStyle(probe).color.match(/[\d.]+/g) ?? [];
			return parts.slice(0, 3).map(Number);
		};
		const luminance = (value: string) => {
			const [r, g, b] = rgb(value).map(channel => {
				const c = channel / 255;
				return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
			});
			return 0.2126 * r + 0.7152 * g + 0.0722 * b;
		};
		const ratio = (front: string, back: string) => {
			const [a, b] = [luminance(front), luminance(back)].sort((x, y) => y - x);
			return Math.round(((a + 0.05) / (b + 0.05)) * 100) / 100;
		};
		const result = {
			text: ratio('--text', '--accent-soft'),
			muted: ratio('--muted', '--surface'),
			mutedOnPanel: ratio('--muted', '--surface-2'),
			ok: ratio('--ok', '--ok-bg'),
			warn: ratio('--warn-text', '--warn-bg'),
			bad: ratio('--bad', '--bad-bg'),
			info: ratio('--info', '--info-bg'),
			icon: ratio('--primary', '--surface')
		};
		probe.remove();
		return result;
	});
}

for (const theme of ['dark', 'light'] as const) {
	test(`the panel uses the ${theme} theme with readable contrast`, async ({ page }) => {
		await page.addInitScript(value => localStorage.setItem('theme', value), theme);
		await mockGateway(page, populatedConfig());
		await page.goto('/');
		const { launcher, panel } = guide(page);

		await launcher.click();
		await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
		const colours = await panel.evaluate(element => {
			const probe = document.createElement('div');
			probe.style.background = 'var(--surface)';
			element.append(probe);
			const surface = getComputedStyle(probe).backgroundColor;
			probe.remove();
			return { panel: getComputedStyle(element).backgroundColor, surface };
		});
		expect(colours.panel).toBe(colours.surface);

		const ratios = await contrastPairs(page);
		for (const [pair, value] of Object.entries(ratios)) {
			expect(value, pair).toBeGreaterThanOrEqual(pair === 'icon' ? 3 : 4.5);
		}
	});
}

test('the launcher holds its place while the page loads', async ({ page }) => {
	await mockGateway(page, populatedConfig());
	let release: () => void = () => {};
	const gate = new Promise<void>(resolve => {
		release = resolve;
	});
	await page.route('**/api/runtime', async route => {
		await gate;
		await json(route, {
			user: { subject: 'ada', name: 'Ada Lovelace', email: null, canLogout: false },
			build: {
				version: 'test',
				gitRevision: 'test',
				rustVersion: 'test',
				buildProfile: 'test',
				buildTarget: 'test'
			},
			ui: { gatewayMode: 'standalone', configStoreMode: 'file' },
			config: {
				llm: true,
				mcp: true,
				ui: false,
				traffic: true,
				binds: true,
				database: false,
				endpoints: {}
			},
			configReload: { synchronized: true, lastError: null }
		});
	});
	await page.goto('/');
	const { launcher } = guide(page);

	await expect(launcher).toBeVisible();
	const before = await launcher.boundingBox();
	release();
	await expect(page.getByRole('button', { name: 'Account: Ada Lovelace' })).toBeVisible();
	expect(await launcher.boundingBox()).toEqual(before);
});

test('control plane mode only reads', async ({ page }) => {
	await mockXdsGateway(page);
	await page.goto('/');
	const { launcher, panel } = guide(page);

	await launcher.click();
	await expect(panel).toContainText('This gateway gets its config from a control plane.');
	await expect(panel.getByRole('button', { name: 'What does this page do?' })).toBeVisible();
	await expect(panel.getByRole('button', { name: 'Add a model' })).toHaveCount(0);
	await expect(panel.getByRole('link', { name: 'Add a model' })).toHaveCount(0);
});
