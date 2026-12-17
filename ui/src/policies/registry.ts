import {
	Activity,
	ArrowDown,
	ArrowUp,
	Braces,
	Cable,
	CircuitBoard,
	Clock3,
	Cookie,
	FileKey2,
	Fingerprint,
	FoldVertical,
	Globe,
	Hourglass,
	KeyRound,
	Layers,
	LockKeyhole,
	Magnet,
	Plug,
	Repeat,
	ScrollText,
	Send,
	Server,
	ShieldAlert,
	ShieldCheck,
	ShieldUser,
	SlidersHorizontal,
	Timer,
	UserLock,
	Wand,
	Workflow
} from 'lucide-react';
import type { ComponentType } from 'react';

import type { PolicyKey } from '@/policies/types';

export const policyUi: Partial<
	Record<
		PolicyKey,
		{
			title: string;
			icon: ComponentType<{ size?: number }>;
			customEditor?:
				| 'sessionAffinity'
				| 'backendTunnel'
				| 'backendTLS'
				| 'http'
				| 'tcp'
				| 'delay'
				| 'concurrencyLimit'
				| 'basicAuth'
				| 'accessLog'
				| 'authorization'
				| 'backendAuth'
				| 'buffer'
				| 'compression'
				| 'cors'
				| 'directResponse'
				| 'extAuthz'
				| 'extProc'
				| 'headerModifier'
				| 'health'
				| 'apiKey'
				| 'jwtAuth'
				| 'localRateLimit'
				| 'mcpAuthentication'
				| 'mcpAuthorization'
				| 'mcpGuardrails'
				| 'oidc'
				| 'remoteRateLimit'
				| 'requireAuthentication'
				| 'retry'
				| 'timeout'
				| 'tracing'
				| 'transformations';
		}
	>
> = {
	accessLog: { title: 'Access logs', icon: ScrollText, customEditor: 'accessLog' },
	apiKey: { title: 'API keys', icon: KeyRound, customEditor: 'apiKey' },
	authorization: {
		title: 'Authorization',
		icon: ShieldCheck,
		customEditor: 'authorization'
	},
	backendAuth: {
		title: 'Backend auth',
		icon: LockKeyhole,
		customEditor: 'backendAuth'
	},
	backendTLS: { title: 'Backend TLS', icon: FileKey2, customEditor: 'backendTLS' },
	backendTunnel: { title: 'Backend tunnel', icon: Cable, customEditor: 'backendTunnel' },
	basicAuth: { title: 'Basic auth', icon: UserLock, customEditor: 'basicAuth' },
	buffer: { title: 'Buffer', icon: Server, customEditor: 'buffer' },
	compression: { title: 'Compression', icon: FoldVertical, customEditor: 'compression' },
	concurrencyLimit: { title: 'Concurrency limit', icon: Layers, customEditor: 'concurrencyLimit' },
	cors: { title: 'CORS', icon: Workflow, customEditor: 'cors' },
	csrf: { title: 'CSRF', icon: Cookie },
	delay: { title: 'Delay', icon: Hourglass, customEditor: 'delay' },
	directResponse: { title: 'Direct response', icon: Send, customEditor: 'directResponse' },
	extAuthz: {
		title: 'External authz',
		icon: CircuitBoard,
		customEditor: 'extAuthz'
	},
	extProc: {
		title: 'External processor',
		icon: SlidersHorizontal,
		customEditor: 'extProc'
	},
	guardrails: { title: 'Guardrails', icon: ShieldAlert },
	health: { title: 'Health', icon: Activity, customEditor: 'health' },
	http: { title: 'HTTP', icon: Globe, customEditor: 'http' },
	jwtAuth: { title: 'JWT auth', icon: FileKey2, customEditor: 'jwtAuth' },
	localRateLimit: {
		title: 'Local rate limit',
		icon: Timer,
		customEditor: 'localRateLimit'
	},
	mcpAuthentication: {
		title: 'MCP authentication',
		icon: KeyRound,
		customEditor: 'mcpAuthentication'
	},
	mcpAuthorization: {
		title: 'MCP authorization',
		icon: ShieldCheck,
		customEditor: 'mcpAuthorization'
	},
	mcpGuardrails: {
		title: 'MCP guardrails',
		icon: ShieldAlert,
		customEditor: 'mcpGuardrails'
	},
	oidc: { title: 'OIDC', icon: Fingerprint, customEditor: 'oidc' },
	remoteRateLimit: {
		title: 'Remote rate limit',
		icon: Braces,
		customEditor: 'remoteRateLimit'
	},
	requireAuthentication: {
		title: 'Require authentication',
		icon: ShieldUser,
		customEditor: 'requireAuthentication'
	},
	retry: { title: 'Retry', icon: Repeat, customEditor: 'retry' },
	sessionAffinity: { title: 'Session affinity', icon: Magnet, customEditor: 'sessionAffinity' },
	tcp: { title: 'TCP', icon: Plug, customEditor: 'tcp' },
	timeout: { title: 'Timeout', icon: Clock3, customEditor: 'timeout' },
	tracing: { title: 'Tracing', icon: Activity, customEditor: 'tracing' },
	requestHeaderModifier: {
		title: 'Request headers',
		icon: ArrowUp,
		customEditor: 'headerModifier'
	},
	responseHeaderModifier: {
		title: 'Response headers',
		icon: ArrowDown,
		customEditor: 'headerModifier'
	},
	transformations: {
		title: 'Transformations',
		icon: Wand,
		customEditor: 'transformations'
	}
};
