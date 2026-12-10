import { tr } from '@/i18n';
import { PolicyCatalogPage } from '@/pages/Policies';
import type { PolicyKey } from '@/policies/types';

const observabilityKeys: PolicyKey[] = ['tracing', 'accessLog'];

export function ObservabilitySettingsPage() {
	return (
		<PolicyCatalogPage
			title={tr('nav.observability')}
			description={tr('tools.settings.observability.description')}
			schemaRoot="LocalFrontendPolicies"
			resourceKind="frontend.policy"
			sections={[
				{
					title: tr('tools.settings.observability.frontendPoliciesSection'),
					keys: observabilityKeys
				}
			]}
			policyKeys={observabilityKeys}
			yamlDescription={tr('tools.settings.observability.yamlDescription')}
			onSavePolicy={(next, key, value) => {
				next.frontendPolicies ??= {};
				(next.frontendPolicies as Record<string, unknown>)[key] = value;
			}}
		/>
	);
}
