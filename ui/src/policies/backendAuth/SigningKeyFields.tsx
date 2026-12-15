import { Input } from 'antd';
import { SlidersHorizontal } from 'lucide-react';
import type { ReactNode } from 'react';

import { EnumSelector } from '@/components/EnumSelector';
import { Field } from '@/components/Primitives';
import {
	type SecretDraft,
	SecretField,
	secretFrom,
	secretToValue
} from '@/policies/backendAuth/common';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';

const signingAlgs = ['RS256', 'RS384', 'RS512', 'PS256', 'ES256', 'ES384'] as const;

export type SigningKeyDraft = {
	signingKey: SecretDraft;
	alg: (typeof signingAlgs)[number];
	kid: string;
};

export function signingKeyFrom(auth: Record<string, unknown> | undefined): SigningKeyDraft {
	return {
		signingKey: secretFrom(auth?.signingKey),
		alg: signingAlgs.find(alg => alg === auth?.alg) ?? 'RS256',
		kid: typeof auth?.kid === 'string' ? auth.kid : ''
	};
}

export function signingKeyToValue(draft: SigningKeyDraft) {
	return { signingKey: secretToValue(draft.signingKey), alg: draft.alg, kid: draft.kid.trim() };
}

export function SigningKeyFields(props: {
	value: SigningKeyDraft;
	at: string;
	filePlaceholder: string;
	tip?: (field: string) => string | undefined;
	showAdvanced: boolean;
	onChange: (changes: Partial<SigningKeyDraft>) => void;
	children: ReactNode;
}) {
	const { value: draft, at, onChange: patch } = props;
	return (
		<>
			{' '}
			<SecretField
				label="Signing key"
				tooltip={props.tip?.('signingKey')}
				path={`${at}.signingKey`}
				value={draft.signingKey}
				onChange={signingKey => patch({ signingKey })}
				placeholder={'-----BEGIN PRIVATE KEY-----\n...'}
				filePlaceholder={props.filePlaceholder}
				multiline
				missing={!secretToValue(draft.signingKey)}
			/>
			<CollapsiblePolicySection
				icon={<SlidersHorizontal size={17} />}
				className="advanced-settings"
				title="Advanced signing settings"
				summary={draft.alg}
				defaultOpen={Boolean(draft.alg !== 'RS256' || draft.kid || props.showAdvanced)}
			>
				<div className="form-grid">
					<Field label="Algorithm" path={`${at}.alg`} tooltip={props.tip?.('alg')}>
						<EnumSelector
							ariaLabel="Algorithm"
							value={draft.alg}
							options={signingAlgs.map(alg => ({ value: alg, label: alg }))}
							onChange={alg => patch({ alg })}
						/>
					</Field>
					<Field label="Key ID" tooltip={props.tip?.('kid')} path={`${at}.kid`}>
						<Input value={draft.kid} onChange={event => patch({ kid: event.target.value })} />
					</Field>
				</div>
				{props.children}
			</CollapsiblePolicySection>
		</>
	);
}
