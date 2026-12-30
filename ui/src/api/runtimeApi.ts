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

export interface ClientOAuthDefaults {
	issuer?: string;
	clientId?: string;
	scopes?: string[];
	authorizationUrl?: string;
	tokenUrl?: string;
}

export interface RuntimeInfo {
	user?: RuntimeUser | null;
	modelHints?: ModelHints;
	build: {
		version: string;
		gitRevision: string;
		rustVersion: string;
		buildProfile: string;
		buildTarget: string;
	};
	ui: {
		clientSetup?: {
			llm?: { baseUrl?: string; oauth?: ClientOAuthDefaults };
			mcp?: { baseUrl?: string };
		};
		gatewayMode: 'standalone' | 'xds';
		configStoreMode: 'file' | 'hybrid' | 'readOnly';
	};
	/** Summary of the last successfully loaded local config. */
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
		};
	};
	/** Standalone config reload state; mirrors the config_synchronized metric. */
	configReload: {
		/** False when the most recent reload failed and the runtime kept the previous config. */
		synchronized: boolean;
		/** Error of the most recent failed reload, if any. */
		lastError: string | null;
	};
	/** JWKS URLs that have not loaded yet; tokens they verify are rejected until a retry succeeds. */
	unavailableJwks: string[];
}

export type RuntimeEndpoint =
	// Served by the listener that serves the UI, below ui.basePath.
	| { kind: 'sameOrigin'; basePath: string; port: number }
	// Served on another port of the host the UI was loaded from.
	| { kind: 'listener'; port: number; scheme: 'http' | 'https' };

export function getRuntimeInfo() {
	return requestJson<RuntimeInfo>('/api/runtime');
}

export interface ModelHints {
	apiKeyEnvVars: string[];
	clouds: {
		aws: { credentials: boolean; region?: string };
		gcp: { credentials: boolean; project?: string; location?: string };
		azure: { credentials: boolean };
	};
}
