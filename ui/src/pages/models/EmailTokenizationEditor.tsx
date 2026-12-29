import { ShieldCheck } from 'lucide-react';

import { Dropdown, Field } from '@/components/Primitives';
import { useConfigResourcesByKind } from '@/hooks';
import { PolicySection } from '@/policies/PolicyLayout';
import type { LlmGuardrail, LlmProvider } from '@/types';

export function EmailTokenizationEditor(props: {
	value: boolean | undefined;
	scope: 'model' | 'provider';
	providerName?: string;
	provider?: LlmProvider;
	disabled?: boolean;
	onChange: (value: boolean | undefined) => void;
}) {
	const providerEmail = props.provider?.defaults?.guardrails?.tokenization?.email;
	const missingProvider = Boolean(props.providerName && !props.provider);
	const global = useConfigResourcesByKind('llm.policy', {
		enabled: props.value === undefined && providerEmail === undefined && !missingProvider
	});
	const guardrails = global.data?.resources.find(resource => resource.id === 'guardrails')?.value as
		| LlmGuardrail
		| undefined;
	const globalEmail = guardrails?.tokenization?.email;
	const effective =
		props.value ?? providerEmail ?? (global.isSuccess ? (globalEmail ?? false) : undefined);
	const source =
		props.value !== undefined
			? `${props.scope} override`
			: providerEmail !== undefined
				? `provider ${props.providerName}`
				: globalEmail !== undefined
					? 'global default'
					: 'default';
	let summary: string;
	if (props.value !== undefined || providerEmail !== undefined) {
		summary = `Effective setting: ${effective ? 'Enabled' : 'Disabled'} (${source}).`;
	} else if (missingProvider) {
		summary = `Effective setting unavailable: provider ${props.providerName} is not available.`;
	} else if (global.forbidden) {
		summary = 'Effective setting unavailable: global guardrails are not accessible.';
	} else if (global.error) {
		summary = 'Effective setting unavailable: global guardrails could not be loaded.';
	} else if (!global.isSuccess) {
		summary = 'Loading inherited setting…';
	} else {
		summary = `Effective setting: ${effective ? 'Enabled' : 'Disabled'} (${source}).`;
	}

	return (
		<PolicySection icon={<ShieldCheck size={17} />} title="Data tokenization (Beta)">
			<Field label="Email tokenization">
				<Dropdown
					ariaLabel="Email tokenization"
					value={props.value === undefined ? 'inherit' : props.value ? 'enabled' : 'disabled'}
					disabled={props.disabled}
					options={[
						{ value: 'inherit', label: 'Inherit' },
						{ value: 'enabled', label: 'Enabled' },
						{ value: 'disabled', label: 'Disabled' }
					]}
					onChange={value => props.onChange(value === 'inherit' ? undefined : value === 'enabled')}
				/>
			</Field>
			<p className="muted-copy">{summary}</p>
			<p className="muted-copy">
				{props.scope === 'provider'
					? 'Inherit uses the global default. Models can override this setting.'
					: 'Inherit uses the named provider setting, then the global default.'}{' '}
				Applies to Chat Completions, including streaming replies.
			</p>
		</PolicySection>
	);
}
