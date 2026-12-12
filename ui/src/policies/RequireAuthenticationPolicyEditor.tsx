import { ShieldCheck } from 'lucide-react';
import { useState } from 'react';

import { StatusBanner } from '@/components/Primitives';
import type { AuthCredential } from '@/gateway-config';
import { OptionCheckbox } from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';

const authCredentialOptions: Array<{
	value: AuthCredential;
	label: string;
	description: string;
}> = [
	{
		value: 'oidc',
		label: 'OIDC',
		description: 'A browser session or ID token from an OIDC policy.'
	},
	{
		value: 'apiKey',
		label: 'API key',
		description: 'A key accepted by an API key policy.'
	},
	{
		value: 'jwtAuth',
		label: 'JWT',
		description: 'A token validated by a JWT auth or MCP authentication policy.'
	},
	{
		value: 'basicAuth',
		label: 'Basic auth',
		description: 'A username and password accepted by a basic auth policy.'
	}
];

export function RequireAuthenticationPolicyEditor(props: {
	formId?: string;
	value: AuthCredential[] | null | undefined;
	saving: boolean;
	onSave: (value: AuthCredential[]) => void;
}) {
	const [accepts, setAccepts] = useState<AuthCredential[]>(props.value ?? []);

	function toggle(credential: AuthCredential, checked: boolean) {
		setAccepts(current =>
			checked ? [...current, credential] : current.filter(item => item !== credential)
		);
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(
					authCredentialOptions.map(option => option.value).filter(value => accepts.includes(value))
				);
			}}
		>
			<PolicySection
				icon={<ShieldCheck size={17} />}
				title="Accepted credentials"
				description="Requests must carry at least one of these. The authentication policies that check them are configured on the gateway or route."
			>
				{authCredentialOptions.map(option => (
					<OptionCheckbox
						key={option.value}
						checked={accepts.includes(option.value)}
						onChange={checked => toggle(option.value, checked)}
						title={option.label}
						description={option.description}
					/>
				))}
			</PolicySection>
			{accepts.length === 0 ? (
				<StatusBanner state="warn" title="Public">
					With nothing selected, unauthenticated requests are allowed.
				</StatusBanner>
			) : null}
		</form>
	);
}
