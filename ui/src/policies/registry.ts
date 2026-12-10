import {
	Activity,
	Braces,
	CircuitBoard,
	FileKey2,
	Fingerprint,
	KeyRound,
	LockKeyhole,
	ScrollText,
	Shield,
	ShieldCheck,
	SlidersHorizontal,
	Timer,
	Workflow
} from 'lucide-react';
import type { ComponentType } from 'react';

import { tr } from '@/i18n';
import type { PolicyEditorKind } from '@/policies/PolicyDrawer';
import { titleFromKey } from '@/policies/policyUtils';
import type { PolicyKey } from '@/policies/types';

export type PolicyUiEntry = {
	readonly title: string;
	icon: ComponentType<{ size?: number }>;
	customEditor?: PolicyEditorKind;
};

function policyEntry(
	title: () => string,
	icon: ComponentType<{ size?: number }>,
	customEditor?: PolicyEditorKind
): PolicyUiEntry {
	return {
		get title() {
			return title();
		},
		icon,
		...(customEditor ? { customEditor } : {})
	};
}

export const policyUi: Partial<Record<PolicyKey, PolicyUiEntry>> = {
	accessLog: policyEntry(() => tr('policies.registry.accessLog'), ScrollText, 'accessLog'),
	apiKey: policyEntry(() => tr('policies.registry.apiKey'), KeyRound),
	authorization: policyEntry(
		() => tr('policies.registry.authorization'),
		ShieldCheck,
		'authorization'
	),
	backendAuth: policyEntry(() => tr('policies.registry.backendAuth'), LockKeyhole, 'backendAuth'),
	basicAuth: policyEntry(() => tr('policies.registry.basicAuth'), LockKeyhole),
	concurrencyLimit: policyEntry(() => tr('policies.registry.concurrencyLimit'), Shield),
	cors: policyEntry(() => tr('policies.registry.cors'), Workflow, 'cors'),
	csrf: policyEntry(() => tr('policies.registry.csrf'), Shield),
	extAuthz: policyEntry(() => tr('policies.registry.extAuthz'), CircuitBoard, 'extAuthz'),
	extProc: policyEntry(() => tr('policies.registry.extProc'), SlidersHorizontal, 'extProc'),
	guardrails: policyEntry(() => tr('policies.registry.guardrails'), Shield),
	jwtAuth: policyEntry(() => tr('policies.registry.jwtAuth'), FileKey2, 'jwtAuth'),
	localRateLimit: policyEntry(
		() => tr('policies.registry.localRateLimit'),
		Timer,
		'localRateLimit'
	),
	mcpAuthentication: policyEntry(
		() => tr('policies.registry.mcpAuthentication'),
		KeyRound,
		'mcpAuthentication'
	),
	mcpAuthorization: policyEntry(
		() => tr('policies.registry.mcpAuthorization'),
		ShieldCheck,
		'mcpAuthorization'
	),
	mcpGuardrails: policyEntry(() => tr('policies.registry.mcpGuardrails'), Shield, 'mcpGuardrails'),
	oidc: policyEntry(() => tr('policies.registry.oidc'), Fingerprint, 'oidc'),
	remoteRateLimit: policyEntry(
		() => tr('policies.registry.remoteRateLimit'),
		Braces,
		'remoteRateLimit'
	),
	retry: policyEntry(() => tr('policies.registry.retry'), Shield),
	timeout: policyEntry(() => tr('policies.registry.timeout'), Shield),
	tracing: policyEntry(() => tr('policies.registry.tracing'), Activity, 'tracing'),
	transformations: policyEntry(
		() => tr('policies.registry.transformations'),
		Shield,
		'transformations'
	)
};

export function policyTitle(key: string): string {
	return policyUi[key as PolicyKey]?.title ?? titleFromKey(key);
}
