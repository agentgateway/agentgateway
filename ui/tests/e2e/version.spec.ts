import { expect, type Page, test } from '@playwright/test';

import { json, mockGateway } from '../fixtures';

const COMMIT = 'dffe42ab7be6017813aa34d1e4c801f18e0835e2';
const REPO = 'https://github.com/agentgateway/agentgateway';
const LONG = '2026.11.1-patch.0+build.1234567890.with-a-long-suffix';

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

// Records clipboard writes and console version lines, then loads the page with a paused clock
// so CopyButton's reset timer can't clear the copy label before it is checked.
async function open(page: Page, path: string) {
	const logs: string[] = [];
	page.on('console', m => m.text().startsWith('Version') && logs.push(m.text()));
	await page.addInitScript(() => {
		const copied: string[] = [];
		Object.assign(window, { copied });
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: { writeText: async (v: string) => void copied.push(v) }
		});
	});
	await page.clock.install();
	await page.goto(path);
	return logs;
}

async function copy(page: Page, label: string) {
	await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 1000);
	await page.getByRole('button', { name: `Copy ${label.toLowerCase()}` }).click();
	await expect(row(page, label).getByRole('button')).toHaveText('Copied');
	return page.evaluate(() => (window as unknown as { copied: string[] }).copied);
}

const chip = (page: Page) => page.locator('.sidebar-version .version-chip');
const row = (page: Page, label: string) =>
	page.locator('.about-row').filter({ has: page.getByText(label, { exact: true }) });

test('release build shows its version and release notes', async ({ page }) => {
	await mockBuild(page, { version: 'v1.8.1' });
	const logs = await open(page, '/');

	await expect(chip(page)).toHaveText('1.8.1');
	await expect(chip(page)).toHaveAccessibleName('Version 1.8.1');
	const links = page.locator('.sidebar-links');
	for (const name of ['GitHub', 'Documentation', 'Feedback'])
		await expect(links.getByRole('link', { name })).toBeVisible();
	await chip(page).hover();
	// Hover colour first, so the no-tooltip check runs after the hover lands.
	await expect(chip(page)).toHaveCSS('color', 'rgb(21, 25, 39)');
	await expect(page.getByRole('tooltip')).toHaveCount(0);

	await chip(page).click();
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
	expect(logs).toEqual(['Version 1.8.1']);
});

test('local build shows its commit', async ({ page }) => {
	await mockBuild(page, { version: 'v1.8.1-12-gabc1234-dirty', gitRevision: `${COMMIT}-dirty` });
	await open(page, '/settings/about');

	await expect(chip(page)).toHaveText('dffe42a');
	await chip(page).hover();
	await expect(page.getByRole('tooltip')).toHaveText(`Commit: ${COMMIT} (local)`);
	await expect(row(page, 'Commit')).toContainText(COMMIT);
	await expect(row(page, 'Version')).toHaveCount(0);
	await expect(page.getByRole('link', { name: 'View release notes' })).toHaveCount(0);
	expect(await copy(page, 'Commit')).toEqual([COMMIT]);

	await page.clock.resume();
	await mockBuild(page, { version: 'unknown' });
	await page.reload();
	await expect(chip(page)).toHaveText('dffe42a');
	await mockBuild(page, { version: 'unknown', gitRevision: 'unknown' });
	await page.reload();
	await expect(page.getByText('Version unknown.', { exact: true })).toBeVisible();
	await expect(page.locator('.sidebar-version')).toHaveCount(0);
});

test('narrow windows show the version in the mobile nav', async ({ page }) => {
	await page.setViewportSize({ width: 800, height: 400 });
	await mockBuild(page, { version: LONG });
	await page.goto('/');

	const mobileChip = page.locator('.mobile-nav-version .version-chip');
	const menu = page.locator('.mobile-nav-popup [role="menu"]');
	await expect(chip(page)).toBeHidden();
	await page.locator('.mobile-nav-trigger').focus();
	await page.keyboard.press('Enter');
	await expect(mobileChip).toBeInViewport({ ratio: 1 });
	await page.keyboard.press('Tab');
	await expect(menu).toBeFocused();
	await page.keyboard.press('Tab');
	await expect(mobileChip).toBeFocused();
	await page.keyboard.press('Shift+Tab');
	await expect(menu).toBeFocused();

	const text = mobileChip.locator('span');
	await expect(text).toHaveCSS('text-overflow', 'ellipsis');
	expect(await text.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true);
	expect((await page.locator('.mobile-nav-popup').boundingBox())?.width).toBe(320);
});
