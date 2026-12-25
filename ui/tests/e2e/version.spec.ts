import { expect, type Page, test } from '@playwright/test';

import { json, mockGateway } from '../fixtures';

const COMMIT = 'dffe42ab7be6017813aa34d1e4c801f18e0835e2';
const REPO = 'https://github.com/agentgateway/agentgateway';

async function mockBuild(page: Page, build: Record<string, string>) {
	await mockGateway(page);
	await page.route('**/api/runtime', route =>
		json(route, {
			build: {
				gitRevision: COMMIT,
				rustVersion: '1.90.0',
				buildProfile: 'release',
				buildTarget: 'x86_64-unknown-linux-gnu',
				...build
			},
			ui: { gatewayMode: 'standalone', configStoreMode: 'file' },
			configReload: { synchronized: true, lastError: null }
		})
	);
}

// Records clipboard writes, and pauses the clock so the `Copied` label stays until checked.
async function copy(page: Page, label: string) {
	await page.evaluate(() => {
		const copied: string[] = [];
		Object.assign(window, { copied });
		Object.defineProperty(navigator, 'clipboard', {
			value: { writeText: async (v: string) => void copied.push(v) }
		});
	});
	await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 1000);
	await page.getByRole('button', { name: `Copy ${label.toLowerCase()}` }).click();
	await expect(row(page, label).getByRole('button')).toHaveText('Copied');
	return page.evaluate(() => (window as unknown as { copied: string[] }).copied);
}

const tag = (page: Page) => page.locator('a.brand-version');
const row = (page: Page, label: string) =>
	page.locator('.about-row').filter({ has: page.getByText(label, { exact: true }) });

test('release build links its version to About', async ({ page }) => {
	await mockBuild(page, { version: 'v1.8.1' });
	await page.clock.install();
	await page.goto('/');

	await expect(tag(page)).toHaveText('1.8.1');
	await expect(tag(page)).toHaveAttribute('title', 'Version: 1.8.1');
	await tag(page).click();
	await expect(page).toHaveURL(/\/settings\/about$/);
	await expect(row(page, 'Version')).toContainText('1.8.1');
	await expect(row(page, 'Commit')).toHaveCount(0);
	await expect(row(page, 'Build Date')).toHaveCount(0);
	await expect(row(page, 'Build')).toContainText('release, x86_64-unknown-linux-gnu');
	await expect(row(page, 'Rust')).toContainText('1.90.0');
	await expect(row(page, 'Repository').getByRole('link')).toHaveAttribute('href', REPO);
	const notes = page.getByRole('link', { name: 'View release notes' });
	await expect(notes).toHaveAttribute('href', `${REPO}/releases/tag/v1.8.1`);
	await expect(notes).toHaveAttribute('target', '_blank');
	expect(await copy(page, 'Version')).toEqual(['1.8.1']);
});

test('local build shows its commit, and an unknown build shows no tag', async ({ page }) => {
	await mockBuild(page, { version: 'v1.8.1-12-gabc1234-dirty', gitRevision: `${COMMIT}-dirty` });
	await page.clock.install();
	await page.goto('/settings/about');

	await expect(tag(page)).toHaveText('dffe42a');
	await expect(tag(page)).toHaveAttribute('title', `Commit: ${COMMIT} (local)`);
	await expect(row(page, 'Commit')).toContainText(COMMIT);
	await expect(row(page, 'Version')).toHaveCount(0);
	await expect(page.getByRole('link', { name: 'View release notes' })).toHaveCount(0);
	expect(await copy(page, 'Commit')).toEqual([COMMIT]);

	await page.clock.resume();
	await mockBuild(page, { version: 'unknown', gitRevision: 'unknown' });
	await page.reload();
	await expect(page.getByText('Version unknown.', { exact: true })).toBeVisible();
	await expect(tag(page)).toHaveCount(0);
});
