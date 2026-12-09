import { useLocale } from '@/i18n';
import { PolicyCatalogPage } from '@/pages/Policies';
import type { PolicyKey } from '@/policies/types';

const observabilityKeys: PolicyKey[] = ['tracing', 'accessLog'];

export function ObservabilitySettingsPage() {
	const { t } = useLocale();
	return (
		<PolicyCatalogPage
			title={t('Observability')}
			description={t('Configure tracing and access logs for all traffic.')}
			schemaRoot="LocalFrontendPolicies"
			resourceKind="frontend.policy"
			sections={[{ title: t('Frontend policies'), keys: observabilityKeys }]}
			policyKeys={observabilityKeys}
			yamlDescription={t('Read-only view of frontend policies.')}
			onSavePolicy={(next, key, value) => {
				next.frontendPolicies ??= {};
				(next.frontendPolicies as Record<string, unknown>)[key] = value;
			}}
		/>
	);
}
