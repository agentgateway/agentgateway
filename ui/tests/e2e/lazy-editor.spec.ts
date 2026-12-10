import { expect, test } from '@playwright/test';

import { mockGateway } from '../fixtures';

test('a failed editor chunk is not retried in a loop and recovers with try again', async ({
	page
}) => {
	let block = true;
	let blocked = 0;
	await page.route(/\/assets\/RawConfigEditor-.*\.js$/, async route => {
		if (!block) return route.fallback();
		blocked++;
		await route.abort();
	});
	await mockGateway(page);
	await page.goto('/raw-config');

	const error = page.getByText("The editor couldn't be displayed.");
	await expect(error).toBeVisible();
	// Preloads and the mounted editor each try a few times at most, never in a render loop.
	expect(blocked).toBeLessThanOrEqual(5);

	block = false;
	await page.getByRole('button', { name: 'Try again' }).click();
	await expect(page.locator('.monaco-editor').first()).toBeVisible();
	await expect(error).toHaveCount(0);
});
