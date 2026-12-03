export async function copyToClipboard(value: string): Promise<boolean> {
	if (navigator.clipboard) {
		try {
			await navigator.clipboard.writeText(value);
			return true;
		} catch {
			// Try copying the selection if the Clipboard API write fails.
		}
	}

	// Selecting text and copying it also works on plain HTTP.
	const focused = document.activeElement;
	const input = document.createElement('textarea');
	input.value = value;
	input.readOnly = true;
	input.style.cssText = 'position:fixed;left:-9999px;top:0;opacity:0';
	try {
		document.body.appendChild(input);
		input.select();
		return document.execCommand('copy');
	} catch {
		return false;
	} finally {
		input.remove();
		if (focused instanceof HTMLElement) focused.focus({ preventScroll: true });
	}
}
