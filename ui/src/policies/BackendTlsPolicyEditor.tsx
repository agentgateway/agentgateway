import { Input, Select } from 'antd';
import { FileKey2, ShieldAlert, SlidersHorizontal } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { Field, FieldGroup } from '@/components/Primitives';
import type { KeyExchangeGroup, LocalBackendTLS } from '@/gateway-config';
import { ListEditor } from '@/policies/ListEditor';
import { OptionCheckbox } from '@/policies/PolicyFormControls';
import { CollapsiblePolicySection, PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

const keyExchangeGroups: KeyExchangeGroup[] = [
	'X25519',
	'P-256',
	'P-384',
	'X25519_MLKEM768',
	'MLKEM1024'
];

export function BackendTlsPolicyEditor(props: {
	formId?: string;
	backendTLS: LocalBackendTLS | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (backendTLS: LocalBackendTLS) => void;
}) {
	const initial = props.backendTLS;
	const [root, setRoot] = useState(initial?.root ?? '');
	const [cert, setCert] = useState(initial?.cert ?? '');
	const [key, setKey] = useState(initial?.key ?? '');
	const [hostname, setHostname] = useState(initial?.hostname ?? '');
	const [subjectAltNames, setSubjectAltNames] = useState(initial?.subjectAltNames ?? []);
	const [alpn, setAlpn] = useState(initial?.alpn ?? []);
	const [groups, setGroups] = useState(initial?.keyExchangeGroups ?? []);
	const [insecure, setInsecure] = useState(initial?.insecure ?? false);
	const [insecureHost, setInsecureHost] = useState(initial?.insecureHost ?? false);
	const merged = useMergedEdits(
		initial,
		cleanEmpty({
			root: root.trim(),
			cert: cert.trim(),
			key: key.trim(),
			hostname: hostname.trim(),
			subjectAltNames,
			alpn,
			keyExchangeGroups: groups,
			insecure: insecure || undefined,
			insecureHost: insecureHost || undefined
		}) as LocalBackendTLS
	);
	const tip = (path: keyof LocalBackendTLS) =>
		props.help.field<LocalBackendTLS>('LocalBackendTLS', path);
	const advancedCount = [subjectAltNames.length, alpn.length, groups.length].filter(Boolean).length;
	const insecureCount = [insecure, insecureHost].filter(Boolean).length;

	if (initial?.spiffe) {
		return <UnsupportedInForm supports="certificate files" />;
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<PolicySection
				icon={<FileKey2 size={17} />}
				title="Certificates"
				description="Files the gateway reads to verify the backend and identify itself."
			>
				<Field label="Root CA bundle" path="root" hint={tip('root')}>
					<Input
						value={root}
						onChange={event => setRoot(event.target.value)}
						placeholder="/etc/agentgateway/backend-ca.pem"
					/>
				</Field>
				<div className="form-grid">
					<Field
						label="Client certificate"
						path="cert"
						tooltip={tip('cert')}
						missing={key.trim() ? !cert.trim() : undefined}
					>
						<Input
							value={cert}
							onChange={event => setCert(event.target.value)}
							placeholder="/etc/agentgateway/client.pem"
						/>
					</Field>
					<Field
						label="Client key"
						path="key"
						tooltip={tip('key')}
						missing={cert.trim() ? !key.trim() : undefined}
					>
						<Input
							value={key}
							onChange={event => setKey(event.target.value)}
							placeholder="/etc/agentgateway/client-key.pem"
						/>
					</Field>
				</div>
			</PolicySection>
			<Field label="Server name" path="hostname" hint={tip('hostname')}>
				<Input
					value={hostname}
					onChange={event => setHostname(event.target.value)}
					placeholder="api.example.com"
				/>
			</Field>
			<CollapsiblePolicySection
				icon={<SlidersHorizontal size={17} />}
				title="Advanced"
				description="Accepted names, ALPN and key exchange."
				summary={advancedCount ? `${advancedCount} set` : undefined}
				defaultOpen={advancedCount > 0}
			>
				<ListEditor
					label="Accepted subject alternative names"
					tooltip={tip('subjectAltNames')}
					values={subjectAltNames}
					onChange={setSubjectAltNames}
					placeholder="api.internal.example.com"
				/>
				<FieldGroup label="ALPN protocols" tooltip={tip('alpn')}>
					<Select<string[]>
						mode="tags"
						aria-label="ALPN protocols"
						value={alpn}
						onChange={setAlpn}
						placeholder="Gateway default"
						options={[
							{ value: 'h2', label: 'h2' },
							{ value: 'http/1.1', label: 'http/1.1' }
						]}
					/>
				</FieldGroup>
				<FieldGroup label="Key exchange groups" tooltip={tip('keyExchangeGroups')}>
					<Select<KeyExchangeGroup[]>
						mode="multiple"
						aria-label="Key exchange groups"
						value={groups}
						onChange={setGroups}
						placeholder="Gateway default"
						options={keyExchangeGroups.map(group => ({ value: group, label: group }))}
					/>
				</FieldGroup>
			</CollapsiblePolicySection>
			<CollapsiblePolicySection
				icon={<ShieldAlert size={17} />}
				title="Insecure options"
				description="Turn off checks that the gateway is talking to the real backend."
				summary={insecureCount ? `${insecureCount} enabled` : undefined}
				defaultOpen={insecureCount > 0}
			>
				<OptionCheckbox
					checked={insecure}
					onChange={setInsecure}
					title="Skip certificate verification"
					description={tip('insecure')}
				/>
				<OptionCheckbox
					checked={insecureHost}
					onChange={setInsecureHost}
					title="Skip hostname verification"
					description={tip('insecureHost')}
				/>
			</CollapsiblePolicySection>
		</form>
	);
}
