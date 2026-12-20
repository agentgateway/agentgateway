import { Button, Dropdown, type MenuProps, message, Space } from 'antd';
import { ChevronDown, FileText, Save } from 'lucide-react';
import { type ReactNode, useContext, useId, useState } from 'react';

import { lazyEditor } from '@/components/lazyEditor';
import { Drawer, DrawerCheckContext, ReasonButton, Tooltip } from '@/components/Primitives';
import { cloneConfig } from '@/config';
import { allowNextHybridFileWrite, useHybridFileWriteOverrideKeys, useRuntimeInfo } from '@/hooks';
import { toYamlText } from '@/policies/policyUtils';
import type { GatewayConfig } from '@/types';

const ConfigDiffMonaco = lazyEditor(() =>
	import('@/components/ConfigDiffMonaco').then(module => module.ConfigDiffMonaco)
);

const hybridFileWriteMessage =
	'File configuration is read-only in hybrid mode. Copy this diff and update the configuration file directly.';
const hybridFileWriteOverrideMessage =
	'Override active. Click to write this change to the configuration file.';

export function ConfigSaveButton(props: {
	saveMenu?: MenuProps;
	children?: ReactNode;
	// Icon-only; the label is its accessible name and tooltip.
	danger?: { icon: ReactNode; label: string };
	disabled?: boolean;
	allowHybridWrite?: boolean;
	hybridFileWriteMessage?: string;
	// Makes this the form's submit button, so Enter in the form goes through the same checks.
	form?: string;
	onClick: () => void;
}) {
	const runtime = useRuntimeInfo();
	const overrideKeysActive = useHybridFileWriteOverrideKeys();
	const fileWriteDisabled =
		runtime.data?.ui.configStoreMode === 'hybrid' && !props.allowHybridWrite;
	// Blocked saves look disabled without hover colours; the override keys make them clickable.
	const blocked = fileWriteDisabled && !overrideKeysActive;
	const reasonId = useId();
	const primary = (
		<Button
			type={props.danger ? 'default' : 'primary'}
			danger={Boolean(props.danger)}
			icon={props.danger?.icon}
			aria-label={props.danger?.label}
			style={blocked ? { opacity: 0.6, pointerEvents: 'none' } : undefined}
			disabled={props.disabled}
			aria-disabled={fileWriteDisabled}
			aria-describedby={fileWriteDisabled ? reasonId : undefined}
			htmlType={props.form ? 'submit' : 'button'}
			form={props.form}
			onClick={event => {
				if (fileWriteDisabled) {
					if ((!event.ctrlKey && !event.metaKey) || !event.shiftKey) return;
					allowNextHybridFileWrite();
				}
				props.onClick();
			}}
		>
			{props.children}
		</Button>
	);
	const button = props.saveMenu ? (
		<Space.Compact style={{ maxWidth: '100%' }}>
			{primary}
			<Dropdown
				menu={props.saveMenu}
				trigger={['click']}
				placement="topRight"
				disabled={props.disabled || blocked}
			>
				<Button
					type="primary"
					aria-label="Choose save action"
					aria-haspopup="menu"
					icon={<ChevronDown size={15} />}
				/>
			</Dropdown>
		</Space.Compact>
	) : (
		primary
	);
	const tooltip = !fileWriteDisabled
		? props.danger?.label
		: overrideKeysActive
			? hybridFileWriteOverrideMessage
			: (props.hybridFileWriteMessage ?? hybridFileWriteMessage);
	if (!tooltip) return button;
	return (
		<Tooltip content={tooltip}>
			<span style={{ display: 'inline-flex', cursor: blocked ? 'not-allowed' : undefined }}>
				{button}
			</span>
			{fileWriteDisabled ? (
				<span id={reasonId} className="visually-hidden">
					{tooltip}
				</span>
			) : null}
		</Tooltip>
	);
}

const configTopLevelOrder = [
	'config',
	'binds',
	'frontendPolicies',
	'policies',
	'workloads',
	'services',
	'backends',
	'routeGroups',
	'gateways',
	'routes',
	'llm',
	'mcp',
	'ui'
];

export function ConfigDiffDrawer(props: {
	title: string;
	original: string;
	modified: string;
	saving?: boolean;
	allowHybridWrite?: boolean;
	saveLabel?: string;
	saveMenu?: MenuProps;
	// A failed save, shown in the drawer since it covers the page.
	error?: string | null;
	onClose: () => void;
	onSave?: () => void;
}) {
	const modelId = useId();
	const modelPath = `inmemory://config-diff/${encodeURIComponent(props.title)}/${encodeURIComponent(modelId)}`;
	const saveButton = props.onSave ? (
		<ConfigSaveButton
			saveMenu={props.saveMenu}
			disabled={props.saving}
			allowHybridWrite={props.allowHybridWrite}
			onClick={props.onSave}
		>
			<Save size={16} />
			{props.saveLabel ?? 'Save'}
		</ConfigSaveButton>
	) : null;
	return (
		<Drawer
			title={props.title}
			variant="nested"
			onClose={props.onClose}
			error={props.error}
			footer={
				<div className="button-row">
					<Button onClick={props.onClose}>Close</Button>
					{saveButton}
				</div>
			}
		>
			<div className="editor-wrap config-diff-editor">
				<ConfigDiffMonaco
					modelPath={modelPath}
					original={props.original}
					modified={props.modified}
				/>
			</div>
		</Drawer>
	);
}

export function ConfigDiffSaveActions(props: {
	config?: GatewayConfig | null;
	allowHybridWrite?: boolean;
	resourceDiff?:
		| { original: unknown; modified: unknown }
		| (() => { original: unknown; modified: unknown });
	diffTitle: string;
	saveLabel: string;
	saveMenu?: MenuProps;
	saving?: boolean;
	saveDisabled?: boolean;
	hybridFileWriteMessage?: string;
	diffDisabled?: boolean;
	form?: string;
	onCancel?: () => void;
	onSave: () => void;
	beforeDiff?: () => boolean;
	applyDiff?: (config: GatewayConfig) => void;
}) {
	const [diff, setDiff] = useState<{
		original: string;
		modified: string;
	} | null>(null);
	const check = useContext(DrawerCheckContext);
	const canDiff = Boolean(props.resourceDiff || (props.config && props.applyDiff));
	const allowHybridWrite = props.allowHybridWrite ?? Boolean(props.resourceDiff);

	function save() {
		if (check && !check()) return;
		props.onSave();
	}

	function viewDiff() {
		if (!canDiff || props.diffDisabled || props.saveDisabled) return;
		if (check && !check()) return;
		if (props.beforeDiff && !props.beforeDiff()) return;
		if (props.resourceDiff) {
			const resourceDiff =
				typeof props.resourceDiff === 'function' ? props.resourceDiff() : props.resourceDiff;
			setDiff({
				original: toYamlText(resourceDiff.original),
				modified: toYamlText(resourceDiff.modified)
			});
			return;
		}
		if (!props.config || !props.applyDiff) return;
		const modified = cloneConfig(props.config);
		try {
			props.applyDiff(modified);
		} catch (error) {
			void message.error(error instanceof Error ? error.message : 'Could not preview changes.');
			return;
		}
		setDiff(configDiffText(props.config, modified));
	}

	return (
		<>
			<div className="button-row">
				{props.onCancel ? <Button onClick={props.onCancel}>Cancel</Button> : null}
				<ReasonButton
					icon={<FileText size={16} />}
					disabled={props.saving || !canDiff || props.diffDisabled || props.saveDisabled}
					reason={props.diffDisabled ? 'No diff' : undefined}
					onClick={viewDiff}
				>
					View diff
				</ReasonButton>
				<ConfigSaveButton
					saveMenu={props.saveMenu}
					disabled={props.saving || props.saveDisabled}
					allowHybridWrite={allowHybridWrite}
					hybridFileWriteMessage={props.hybridFileWriteMessage}
					form={props.form}
					onClick={save}
				>
					<Save size={16} />
					{props.saveLabel}
				</ConfigSaveButton>
			</div>
			{diff ? (
				<ConfigDiffDrawer
					title={props.diffTitle}
					original={diff.original}
					modified={diff.modified}
					saving={props.saving}
					allowHybridWrite={allowHybridWrite}
					saveLabel={props.saveLabel}
					saveMenu={props.saveMenu}
					onClose={() => setDiff(null)}
					onSave={() => {
						setDiff(null);
						props.onSave();
					}}
				/>
			) : null}
		</>
	);
}

export function configDiffText(original: GatewayConfig, modified: GatewayConfig) {
	return {
		original: toYamlText(original),
		modified: toYamlText(orderConfigForDiff(original, modified))
	};
}

function orderConfigForDiff(original: GatewayConfig, modified: GatewayConfig) {
	const remaining = new Set(Object.keys(modified));
	const ordered: Record<string, unknown> = {};

	function add(key: string) {
		if (!remaining.has(key)) return;
		ordered[key] = (modified as Record<string, unknown>)[key];
		remaining.delete(key);
	}

	for (const key of Object.keys(original)) {
		add(key);
		if (key === 'binds') {
			add('gateways');
			add('routes');
		}
	}
	for (const key of configTopLevelOrder) add(key);
	for (const key of Object.keys(modified)) add(key);

	return ordered as GatewayConfig;
}
