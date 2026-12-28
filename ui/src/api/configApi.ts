import { message } from 'antd';

import { ensureOk, requestJson, requestJsonApi, requestText } from '@/api/base';
import type { GatewayConfig } from '@/types';

export async function requestConfigWrite<T>(path: string, init: RequestInit): Promise<T> {
	const response = await requestJsonApi(`${path}?waitForReload=true`, init);
	if (response.status === 500 || response.status === 504) {
		// A committed write can include a one-time API key even when the reload fails.
		const saved = await response
			.clone()
			.json()
			.catch(() => null);
		if (typeof saved?.error === 'string' && saved.response != null) {
			void message.warning(saved.error, 10);
			return saved.response;
		}
	}
	await ensureOk(response);
	return response.json();
}

export function getConfig() {
	return requestJson<GatewayConfig>('/api/config');
}

export function writeConfig(config: GatewayConfig) {
	return requestConfigWrite<{ status: string; message: string }>('/api/config', {
		method: 'POST',
		body: JSON.stringify(config)
	});
}

/** The configuration file as it is on disk, comments included. */
export function getRawConfig() {
	return requestText('/api/config/raw');
}

/** Writes the YAML text verbatim; the server validates it before replacing the file. */
export function writeRawConfig(text: string) {
	return requestConfigWrite<{ status: string; message: string }>('/api/config/raw', {
		method: 'POST',
		headers: { 'Content-Type': 'application/yaml' },
		body: text
	});
}
