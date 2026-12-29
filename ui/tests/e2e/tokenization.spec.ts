import { expect, type Page, test } from '@playwright/test';
import { dump } from 'js-yaml';
import type { editor as MonacoEditor } from 'monaco-editor';

import type { LlmGuardrail, LlmModel, LlmProvider } from '../../src/types';
import { emptyConfig, mockGateway, type TestConfig } from '../fixtures';

declare global {
	interface Window {
		__schemaYamlEditor?: MonacoEditor.IStandaloneCodeEditor;
	}
}

const otherGuards: LlmGuardrail = {
	streaming: 'Enabled',
	request: [{ regex: { action: 'audit', rules: [{ builtin: 'email' }] } }],
	response: [{ regex: { action: 'audit', rules: [{ builtin: 'ssn' }] } }]
};
const otherDefaults = { defaults: { temperature: 0.25 }, auth: { key: '$PROVIDER_KEY' } };

function scopedConfig() {
	const config = emptyConfig();
	config.llm = {
		...(config.llm as Record<string, unknown>),
		policies: { guardrails: { tokenization: { email: true } } },
		providers: [
			{
				name: 'email-off',
				provider: 'openAI',
				defaults: { ...otherDefaults, guardrails: { tokenization: { email: false } } }
			},
			{
				name: 'email-on',
				provider: 'openAI',
				defaults: { guardrails: { tokenization: { email: true } } }
			}
		],
		models: [
			{
				name: 'scoped-model',
				provider: { reference: 'email-off' },
				params: { model: 'gpt-4o-mini' },
				guardrails: { ...structuredClone(otherGuards), tokenization: { email: true } }
			}
		]
	};
	return config;
}

function llm(config: TestConfig) {
	return config.llm as { models: LlmModel[]; providers: LlmProvider[] };
}

async function chooseEmailTokenization(page: Page, option: string) {
	await page.getByRole('combobox', { name: 'Email tokenization', exact: true }).click();
	await page.getByRole('option', { name: option, exact: true }).click();
}

async function expectEmailTokenization(page: Page, option: string) {
	await expect(
		page.locator('.ant-select').filter({
			has: page.getByRole('combobox', { name: 'Email tokenization', exact: true })
		})
	).toContainText(option);
}

async function openModel(page: Page) {
	await page
		.getByRole('row', { name: /scoped-model/ })
		.getByRole('button', { name: 'Edit model', exact: true })
		.click();
	await page.getByRole('button', { name: 'Advanced', exact: true }).click();
}

test('provider email tokenization round-trips all states without changing other defaults', async ({
	page
}) => {
	const config = scopedConfig();
	const originalModels = structuredClone(llm(config).models);
	const gateway = await mockGateway(page, config);
	await page.goto('/llm/models');
	for (const [index, state] of ['Enabled', 'Disabled', 'Inherit'].entries()) {
		await page.getByRole('button', { name: 'Edit provider email-off', exact: true }).click();
		await expectEmailTokenization(
			page,
			index === 0 ? 'Disabled' : index === 1 ? 'Enabled' : 'Disabled'
		);
		await chooseEmailTokenization(page, state);
		await expect(
			page.getByText(
				`Effective setting: ${state === 'Disabled' ? 'Disabled' : 'Enabled'} (${state === 'Inherit' ? 'global default' : 'provider override'}).`,
				{ exact: true }
			)
		).toBeVisible();
		await page.getByRole('button', { name: 'Save provider', exact: true }).click();
		await expect(page.getByRole('dialog')).toHaveCount(0);
		await expect.poll(() => gateway.postedConfigs.length).toBe(index + 1);
		const saved = llm(gateway.postedConfigs[index]);
		const defaults = saved.providers.find(provider => provider.name === 'email-off')?.defaults;
		expect(defaults).toMatchObject(otherDefaults);
		if (state === 'Inherit') {
			expect(defaults?.guardrails?.tokenization).toBeUndefined();
		} else {
			expect(defaults?.guardrails?.tokenization?.email).toBe(state === 'Enabled');
		}
		expect(saved.models).toEqual(originalModels);
		await page.reload();
	}
	await page.getByRole('button', { name: 'Edit provider email-off', exact: true }).click();
	await expectEmailTokenization(page, 'Inherit');
	await expect(
		page.getByText('Effective setting: Enabled (global default).', { exact: true })
	).toBeVisible();
});

test('model email tokenization round-trips all states and preserves request and response guards', async ({
	page
}) => {
	const config = scopedConfig();
	const originalProviders = structuredClone(llm(config).providers);
	const gateway = await mockGateway(page, config);
	await page.goto('/llm/models');
	for (const [index, state] of ['Inherit', 'Disabled', 'Enabled'].entries()) {
		await openModel(page);
		await expectEmailTokenization(
			page,
			index === 0 ? 'Enabled' : index === 1 ? 'Inherit' : 'Disabled'
		);
		await chooseEmailTokenization(page, state);
		await expect(
			page.getByText(
				`Effective setting: ${state === 'Enabled' ? 'Enabled' : 'Disabled'} (${state === 'Inherit' ? 'provider email-off' : 'model override'}).`,
				{ exact: true }
			)
		).toBeVisible();
		await page.getByRole('button', { name: 'Save model', exact: true }).click();
		await expect(page.getByRole('dialog')).toHaveCount(0);
		await expect.poll(() => gateway.postedConfigs.length).toBe(index + 1);
		const saved = llm(gateway.postedConfigs[index]);
		const model = saved.models.find(model => model.name === 'scoped-model');
		expect(model?.guardrails).toEqual({
			...otherGuards,
			...(state === 'Inherit' ? {} : { tokenization: { email: state === 'Enabled' } })
		});
		expect(saved.providers).toEqual(originalProviders);
		await page.reload();
	}
	await openModel(page);
	await expectEmailTokenization(page, 'Enabled');
});

test('model inherited email tokenization follows the selected provider', async ({ page }) => {
	const config = scopedConfig();
	delete llm(config).models[0].guardrails?.tokenization;
	await mockGateway(page, config);
	await page.goto('/llm/models');
	await openModel(page);
	await expect(
		page.getByText('Effective setting: Disabled (provider email-off).', { exact: true })
	).toBeVisible();
	await page
		.locator('.model-step')
		.filter({ has: page.getByRole('heading', { name: 'Provider', exact: true }) })
		.getByRole('button', { name: 'Edit', exact: true })
		.click();
	await page.locator('.provider-tile', { hasText: 'email-on' }).click();
	await expectEmailTokenization(page, 'Inherit');
	await expect(
		page.getByText('Effective setting: Enabled (provider email-on).', { exact: true })
	).toBeVisible();
});

test('inaccessible global guardrails do not appear as disabled tokenization', async ({ page }) => {
	const config = scopedConfig();
	delete llm(config).providers[0].defaults?.guardrails?.tokenization;
	delete llm(config).models[0].guardrails?.tokenization;
	const gateway = await mockGateway(page, config);
	await page.route('**/api/config/resources/llm.policy**', route =>
		route.fulfill({ status: 403, json: { message: 'forbidden' } })
	);
	await page.goto('/llm/models');
	await page.getByRole('button', { name: 'Edit provider email-off', exact: true }).click();
	await expect(
		page.getByText('Effective setting unavailable: global guardrails are not accessible.', {
			exact: true
		})
	).toBeVisible();
	await chooseEmailTokenization(page, 'Disabled');
	await expect(
		page.getByText('Effective setting: Disabled (provider override).', { exact: true })
	).toBeVisible();
	await page.getByRole('button', { name: 'Save provider', exact: true }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	await openModel(page);
	await expect(
		page.getByText('Effective setting: Disabled (provider email-off).', { exact: true })
	).toBeVisible();
});

test('model raw edits return to the form and clearing tokenization does not restore the old override', async ({
	page
}) => {
	const config = scopedConfig();
	const gateway = await mockGateway(page, config);
	await page.goto('/llm/models');
	await openModel(page);
	await page.getByRole('button', { name: 'Raw', exact: true }).click();
	const editor = page.locator('.policy-yaml-editor .monaco-editor');
	await expect(editor).toBeVisible({ timeout: 10_000 });
	const raw = dump({
		...llm(config).models[0],
		guardrails: { ...otherGuards, tokenization: { email: false } }
	});
	await expect
		.poll(() => page.evaluate(() => window.__schemaYamlEditor?.getModel()?.uri.path))
		.toBe('/agentgateway-drawer-raw.yaml');
	await page.evaluate(value => window.__schemaYamlEditor?.getModel()?.setValue(value), raw);
	await expect
		.poll(() => page.evaluate(() => window.__schemaYamlEditor?.getModel()?.getValue()))
		.toBe(raw);
	await expect(page.getByText('Invalid configuration', { exact: true })).toHaveCount(0);
	await page.getByRole('button', { name: 'Raw', exact: true }).click();
	await page.getByRole('button', { name: 'Advanced', exact: true }).click();
	await expectEmailTokenization(page, 'Disabled');
	await chooseEmailTokenization(page, 'Inherit');
	await page.getByRole('button', { name: 'Save model', exact: true }).click();
	await expect.poll(() => gateway.postedConfigs.length).toBe(1);
	expect(llm(gateway.postedConfigs[0]).models[0].guardrails).toEqual(otherGuards);
	await expect(page.getByRole('dialog')).toHaveCount(0);
	await page.reload();
	await openModel(page);
	await expectEmailTokenization(page, 'Inherit');
});

test('a hidden named provider does not fall through to the global default', async ({ page }) => {
	const config = scopedConfig();
	delete llm(config).models[0].guardrails?.tokenization;
	await mockGateway(page, config);
	await page.route('**/api/config/resources/llm.provider**', route =>
		route.fulfill({ status: 403, json: { message: 'forbidden' } })
	);
	await page.goto('/llm/models');
	await openModel(page);
	await expect(
		page.getByText('Effective setting unavailable: provider email-off is not available.', {
			exact: true
		})
	).toBeVisible();
	await chooseEmailTokenization(page, 'Enabled');
	await expect(
		page.getByText('Effective setting: Enabled (model override).', { exact: true })
	).toBeVisible();
});

for (const scope of ['provider', 'model'] as const) {
	test(`file-owned ${scope} tokenization cannot be saved in hybrid mode`, async ({ page }) => {
		const gateway = await mockGateway(page, scopedConfig());
		const configWrites: string[] = [];
		page.on('request', request => {
			if (
				['POST', 'PUT', 'PATCH', 'DELETE'].includes(request.method()) &&
				new URL(request.url()).pathname.startsWith('/api/config')
			) {
				configWrites.push(request.url());
			}
		});
		gateway.useHybridStore();
		await page.goto('/llm/models');
		if (scope === 'provider') {
			await page.getByRole('button', { name: 'Edit provider email-off', exact: true }).click();
			await chooseEmailTokenization(page, 'Enabled');
		} else {
			await openModel(page);
			await chooseEmailTokenization(page, 'Disabled');
		}
		await expect(page.getByRole('button', { name: `Save ${scope}`, exact: true })).toBeDisabled();
		await page.getByRole('button', { name: 'View diff', exact: true }).click();
		const diff = page.locator('.drawer.nested');
		await expect(
			diff.getByRole('heading', { name: new RegExp(`${scope} resource diff`, 'i') })
		).toBeVisible();
		await expect(
			diff.getByText(
				'File configuration is read-only in hybrid mode. Copy this diff and update the configuration file directly.',
				{ exact: true }
			)
		).toBeVisible();
		await expect(diff.getByRole('button', { name: 'Save', exact: true })).toHaveCount(0);
		expect(configWrites).toHaveLength(0);
		expect(gateway.postedConfigs).toHaveLength(0);
	});
}
