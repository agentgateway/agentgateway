import { expect, type Page, test } from '@playwright/test';

import { json, mockGateway } from '../fixtures';

const COMMIT = 'dffe42ab7be6017813aa34d1e4c801f18e0835e2';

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

// Records clipboard writes, or makes every copy path fail.
async function stubClipboard(page: Page, fail = false) {
	await page.addInitScript(failing => {
		const copied: string[] = [];
		Object.assign(window, { copied });
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: {
				writeText: async (value: string) => {
					if (failing) throw new Error('denied');
					copied.push(value);
				}
			}
		});
		if (failing) document.execCommand = () => false;
	}, fail);
}

// Freezes page time, so CopyButton's reset timer can't clear the feedback before it is checked.
async function pauseClock(page: Page) {
	// A second ahead, since page time keeps moving until the pause lands.
	await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 1000);
}

const copied = (page: Page) =>
	page.evaluate(() => (window as unknown as { copied: string[] }).copied);
const chip = (page: Page) => page.locator('.sidebar-version .version-chip');
const row = (page: Page, label: string) =>
	page.locator('.about-row').filter({ has: page.getByText(label, { exact: true }) });

test('release build shows its version and links to its release notes', async ({ page }) => {
	const logs: string[] = [];
	page.on('console', message => {
		if (message.text().startsWith('Version')) logs.push(message.text());
	});
	await stubClipboard(page);
	await mockBuild(page, { version: 'v1.8.1' });
	await page.clock.install();
	await page.goto('/');

	await expect(chip(page)).toHaveText('1.8.1');
	await expect(chip(page)).toHaveAccessibleName('Version 1.8.1');
	const links = page.locator('.sidebar-links');
	await expect(links.getByRole('link', { name: 'GitHub' })).toHaveAttribute(
		'href',
		'https://github.com/agentgateway/agentgateway'
	);
	await expect(links.getByRole('link', { name: 'Documentation' })).toHaveAttribute(
		'href',
		'https://agentgateway.dev/docs/standalone/latest/'
	);
	await expect(links.getByRole('link', { name: 'Feedback' })).toHaveAttribute(
		'href',
		/^https:\/\/github\.com\/agentgateway\/agentgateway\/issues\/new\?title=UI%20feedback/
	);
	await expect(page.locator('.brand')).not.toContainText('1.8.1');
	await chip(page).hover();
	// Hover text colour first, so the no-tooltip check runs after the hover lands.
	await expect(chip(page)).toHaveCSS('color', 'rgb(21, 25, 39)');
	await expect(page.getByRole('tooltip')).toHaveCount(0);

	await chip(page).click();
	await expect(page).toHaveURL(/\/settings\/about$/);
	await expect(page.getByText('Version Information', { exact: true })).toBeVisible();
	await expect(row(page, 'Version')).toContainText('1.8.1');
	await expect(row(page, 'Commit')).toHaveCount(0);
	await expect(row(page, 'Build Date')).toHaveCount(0);
	await expect(row(page, 'Build')).toContainText('release, x86_64-unknown-linux-gnu');
	await expect(row(page, 'Rust')).toContainText('1.90.0');
	await expect(row(page, 'Repository').getByRole('link')).toHaveAttribute(
		'href',
		'https://github.com/agentgateway/agentgateway'
	);
	const notes = page.getByRole('link', { name: 'View release notes' });
	await expect(notes).toHaveAttribute(
		'href',
		'https://github.com/agentgateway/agentgateway/releases/tag/v1.8.1'
	);
	await expect(notes).toHaveAttribute('target', '_blank');

	await pauseClock(page);
	await page.getByRole('button', { name: 'Copy version' }).click();
	await expect(row(page, 'Version').getByRole('button')).toHaveText('Copied');
	expect(await copied(page)).toEqual(['1.8.1']);
	expect(logs).toEqual(['Version 1.8.1']);
});

test('local build shows its commit', async ({ page }) => {
	const logs: string[] = [];
	page.on('console', message => {
		if (message.text().startsWith('Version')) logs.push(message.text());
	});
	await stubClipboard(page);
	await mockBuild(page, {
		version: 'v1.8.1-12-gabc1234-dirty',
		gitRevision: `${COMMIT}-dirty`,
		buildProfile: '',
		rustVersion: ''
	});
	await page.clock.install();
	await page.goto('/settings/about');

	await expect(chip(page)).toHaveText('dffe42a');
	await expect(chip(page)).toHaveAccessibleName(`Version ${COMMIT} (local build)`);
	await expect(chip(page)).toHaveAttribute('href', '/settings/about');
	await chip(page).hover();
	await expect(page.getByRole('tooltip')).toHaveText(`Commit: ${COMMIT} (local)`);

	await expect(row(page, 'Commit')).toContainText(COMMIT);
	await expect(row(page, 'Version')).toHaveCount(0);
	await expect(row(page, 'Build')).toHaveCount(0);
	await expect(row(page, 'Rust')).toHaveCount(0);
	await expect(row(page, 'Repository')).toHaveCount(1);
	await expect(page.getByRole('link', { name: 'View release notes' })).toHaveCount(0);

	await pauseClock(page);
	await page.getByRole('button', { name: 'Copy commit' }).click();
	await expect(row(page, 'Commit').getByRole('button')).toHaveText('Copied');
	expect(await copied(page)).toEqual([COMMIT]);
	expect(logs).toEqual([`Version dffe42a (local build), commit ${COMMIT}`]);
});

test('unknown build shows no version', async ({ page }) => {
	await mockBuild(page, { version: 'unknown', gitRevision: 'unknown' });
	await page.goto('/settings/about');

	await expect(page.getByText('Version unknown.', { exact: true })).toBeVisible();
	await expect(page.locator('.about-card')).toHaveCount(0);
	await expect(page.locator('.sidebar-version')).toHaveCount(0);
});

test('a dirty tagged build shows as a local build', async ({ page }) => {
	await mockBuild(page, { version: 'v1.8.1-dirty' });
	await page.goto('/settings/about');

	await expect(chip(page)).toHaveText('dffe42a');
	await expect(row(page, 'Commit')).toContainText(COMMIT);
	await expect(page.getByRole('link', { name: 'View release notes' })).toHaveCount(0);
});

test('a cut-off release version shows in full in the tooltip', async ({ page }) => {
	const long = '2026.11.1-patch.0+build.1234567890.with-a-long-suffix';
	await mockBuild(page, { version: long });
	await page.goto('/');

	await expect(chip(page)).toHaveText(long);
	await chip(page).hover();
	await expect(page.getByRole('tooltip')).toHaveText(`Version: ${long}`);
});

test('a failed copy says so in place', async ({ page }) => {
	await stubClipboard(page, true);
	await mockBuild(page, { version: '1.8.1' });
	await page.clock.install();
	await page.goto('/settings/about');

	await pauseClock(page);
	await page.getByRole('button', { name: 'Copy version' }).click();
	await expect(row(page, 'Version').getByRole('button')).toHaveText('Copy failed');
});

test('narrow windows show the version in the mobile nav', async ({ page }) => {
	await page.setViewportSize({ width: 800, height: 800 });
	await mockBuild(page, { version: '1.8.1' });
	await page.goto('/');

	const trigger = page.locator('.mobile-nav-trigger');
	const mobileChip = page.locator('.mobile-nav-version .version-chip');
	const menu = page.locator('.mobile-nav-popup [role="menu"]');
	await expect(trigger).toBeVisible();
	await expect(chip(page)).toBeHidden();
	await trigger.focus();
	await page.keyboard.press('Enter');
	await expect(mobileChip).toHaveText('1.8.1');
	await page.keyboard.press('Tab');
	await expect(menu).toBeFocused();
	await page.keyboard.press('Tab');
	await expect(mobileChip).toBeFocused();
	await page.keyboard.press('Shift+Tab');
	await expect(menu).toBeFocused();
	await page.keyboard.press('Tab');
	await expect(mobileChip).toBeFocused();
	await page.keyboard.press('Enter');
	await expect(page).toHaveURL(/\/settings\/about$/);
	await expect(mobileChip).toBeHidden();
});

test('short windows keep the mobile nav version on screen', async ({ page }) => {
	await page.setViewportSize({ width: 980, height: 400 });
	await mockBuild(page, { version: '1.8.1' });
	await page.goto('/');

	await page.locator('.mobile-nav-trigger').click();
	await expect(page.locator('.mobile-nav-version .version-chip')).toBeInViewport({ ratio: 1 });
});

test('a long version stays inside the mobile nav width', async ({ page }) => {
	await page.setViewportSize({ width: 800, height: 800 });
	await mockBuild(page, { version: '2026.11.1-patch.0+build.1234567890.with-a-long-suffix' });
	await page.goto('/');

	await page.locator('.mobile-nav-trigger').click();
	const text = page.locator('.mobile-nav-version .version-chip span');
	await expect(text).toHaveCSS('text-overflow', 'ellipsis');
	expect(await text.evaluate(el => el.scrollWidth > el.clientWidth)).toBe(true);
	expect((await page.locator('.mobile-nav-popup').boundingBox())?.width).toBe(320);
});
