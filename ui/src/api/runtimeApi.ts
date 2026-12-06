import { requestJson } from '@/api/base';

export interface RuntimeUser {
	/** Identity resolved by config.standardAttributes.user, including its default mapping. */
	subject: string | null;
	/** Optional profile details from validated JWT claims. */
	name: string | null;
	email: string | null;
	/** True only for a validated browser session with logout available. */
	canLogout: boolean;
}

export interface RuntimeInfo {
	user?: RuntimeUser | null;
	build: {
		version: string;
		gitRevision: string;
		rustVersion: string;
		buildProfile: string;
		buildTarget: string;
	};
	ui: {
		gatewayMode: 'standalone' | 'xds';
		configStoreMode: 'file' | 'hybrid' | 'readOnly';
		/** True when the page came from the admin listener, which serves no gateway routes. */
		servedByAdmin?: boolean;
	};
	/** Which sections the effective config sets. Absent when the config cannot be read. */
	config?: {
		llm: boolean;
		mcp: boolean;
		/** Whether the config has a ui section. */
		ui: boolean;
		traffic: boolean;
		binds: boolean;
		/** Whether config.database is set. */
		database: boolean;
		/** Where the browser reaches each surface. A surface the config does not set has none. */
		endpoints: {
			llm?: RuntimeEndpoint;
			mcp?: RuntimeEndpoint;
			/** The gateway listener the UI is attached to. */
			ui?: RuntimeEndpoint;
		};
	};
	/** Standalone config reload state; mirrors the config_synchronized metric. */
	configReload: {
		/** False when the most recent reload failed and the runtime kept the previous config. */
		synchronized: boolean;
		/** Error of the most recent failed reload, if any. */
		lastError: string | null;
	};
}

export type RuntimeEndpoint =
	// Served by the listener that serves the UI, below ui.basePath.
	| { kind: 'sameOrigin'; basePath: string }
	// Served on another port of the host the UI was loaded from.
	| { kind: 'listener'; port: number; scheme: 'http' | 'https' };

export function getRuntimeInfo() {
	return requestJson<RuntimeInfo>('/api/runtime');
}
