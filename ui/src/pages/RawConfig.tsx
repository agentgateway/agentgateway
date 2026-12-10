import { useNavigate } from '@tanstack/react-router';
import { Button, Table, Tabs } from 'antd';
import { Download, FileText, RotateCcw, Save, Trash2 } from 'lucide-react';
import { Fragment, lazy, Suspense, useEffect, useRef, useState } from 'react';

import type { ConfigResource } from '@/api/configResourcesApi';
import { ConfigDiffDrawer, ConfigSaveButton } from '@/components/ConfigDiffDrawer';
import { CopyButton } from '@/components/CopyButton';
import {
	ConfirmDialog,
	JsonBlock,
	PageHeader,
	Panel,
	StatusBanner,
	Tooltip
} from '@/components/Primitives';
import { validateGatewayConfig } from '@/configValidation';
import { contentKeys } from '@/contentKeys';
import { maskKey } from '@/credentialDisplay';
import {
	useConfigDumpMode,
	useConfigResources,
	useDeleteConfigResource,
	useHybridFileWriteOverrideKeys,
	useRawConfigText,
	useRuntimeInfo,
	useUpdateRawConfig
} from '@/hooks';
import { currentLanguage, tr, translateBackendError } from '@/i18n';
import { detectLineEnding } from '@/lineEnding';
import { parseYamlText } from '@/policies/policyUtils';
import type { GatewayConfig } from '@/types';

const LazyRawConfigEditor = lazy(() =>
	import('@/components/RawConfigEditor').then(module => ({
		default: module.RawConfigEditor
	}))
);

export function RawConfigPage() {
	const mode = useConfigDumpMode();
	const navigate = useNavigate();

	useEffect(() => {
		if (mode.data?.mode === 'dump') void navigate({ to: '/' });
	}, [mode.data?.mode, navigate]);

	if (mode.isLoading) {
		return (
			<div className="page-stack">
				<StatusBanner state="loading" title={tr('tools.rawConfig.detectingMode')} />
			</div>
		);
	}
	if (mode.data?.mode === 'dump') return null;
	return <RawConfigEditorPage />;
}

function RawConfigEditorPage() {
	const config = useRawConfigText();
	const runtime = useRuntimeInfo();
	const hybrid = runtime.data?.ui.configStoreMode === 'hybrid';
	const resources = useConfigResources({ enabled: hybrid });
	const [view, setView] = useState<'file' | 'database'>('file');
	const update = useUpdateRawConfig();
	const initialText = config.data ?? '';
	const [text, setText] = useState(initialText);
	const [error, setError] = useState<string | null>(null);
	const [savedText, setSavedText] = useState<string | null>(null);
	const [diffOpen, setDiffOpen] = useState(false);
	const previousInitialText = useRef(initialText);
	const dirty = text !== initialText;
	const showSaved = Boolean(savedText && text === savedText && initialText === savedText);

	useEffect(() => {
		if (previousInitialText.current !== initialText) {
			if (!text || text === previousInitialText.current) setText(initialText);
			previousInitialText.current = initialText;
		}
	}, [initialText, text]);

	function updateText(next: string) {
		setText(next);
		setError(null);
		setSavedText(null);
		setDiffOpen(false);
		update.reset();
	}

	async function save() {
		setError(null);
		setSavedText(null);
		try {
			const parsed = parseYamlText(text);
			if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
				throw new Error(tr('tools.rawConfig.mustBeYamlObject'));
			}
			await validateGatewayConfig(parsed as GatewayConfig);
			await update.mutateAsync(text);
			setSavedText(text);
		} catch (err) {
			setError(
				err instanceof Error
					? translateBackendError(err.message)
					: tr('tools.rawConfig.invalidYaml')
			);
		}
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('nav.rawConfiguration')}
				description={
					view === 'file'
						? tr('tools.rawConfig.fileDescription')
						: tr('tools.rawConfig.databaseDescription')
				}
				actions={
					view === 'file' ? (
						<div className="button-row">
							<CopyButton value={text} disabled={!text} />
							<Button
								icon={<Download size={16} />}
								disabled={!text}
								onClick={() => downloadConfig(text)}
							>
								{tr('tools.rawConfig.download')}
							</Button>
							<Button
								icon={<RotateCcw size={16} />}
								disabled={!dirty || update.isPending}
								onClick={() => updateText(initialText)}
							>
								{tr('common.reset')}
							</Button>
							<Button
								icon={<FileText size={16} />}
								disabled={!dirty || update.isPending}
								onClick={() => setDiffOpen(true)}
							>
								{tr('common.viewDiff')}
							</Button>
							<ConfigSaveButton disabled={!dirty || update.isPending} onClick={() => void save()}>
								<Save size={16} />
								{tr('common.save')}
							</ConfigSaveButton>
						</div>
					) : null
				}
			/>

			{hybrid ? (
				<Tabs
					className="raw-config-view-tabs"
					activeKey={view}
					onChange={key => setView(key as 'file' | 'database')}
					items={[
						{ key: 'file', label: tr('tools.rawConfig.tabs.file') },
						{ key: 'database', label: tr('tools.rawConfig.tabs.database') }
					]}
				/>
			) : null}

			{view === 'file' && config.isError ? (
				<StatusBanner state="bad" title={tr('tools.rawConfig.apiUnavailable')}>
					{config.error.message}
				</StatusBanner>
			) : null}
			{view === 'file' && error ? (
				<StatusBanner state="bad" title={tr('common.saveFailed')}>
					{error}
				</StatusBanner>
			) : null}
			{view === 'file' && showSaved ? (
				<StatusBanner state="ok" title={tr('tools.rawConfig.saved')} />
			) : null}

			{view === 'file' ? (
				<Panel>
					<Suspense
						fallback={
							<div className="editor-wrap raw-config-editor loading-panel">
								{tr('tools.rawConfig.loadingEditor')}
							</div>
						}
					>
						<LazyRawConfigEditor
							invalid={Boolean(error)}
							lineEnding={detectLineEnding(initialText)}
							value={text}
							onChange={updateText}
							onSave={() => void save()}
						/>
					</Suspense>
				</Panel>
			) : (
				<DatabaseResourcesPanel
					loading={resources.isLoading}
					error={resources.error?.message}
					resources={resources.data?.resources ?? []}
				/>
			)}
			{view === 'file' && diffOpen ? (
				<ConfigDiffDrawer
					title={tr('tools.rawConfig.diffTitle')}
					original={initialText}
					modified={text}
					saving={update.isPending}
					onClose={() => setDiffOpen(false)}
					onSave={() => void save()}
				/>
			) : null}
		</div>
	);
}

function DatabaseResourcesPanel(props: {
	loading: boolean;
	error?: string;
	resources: ConfigResource[];
}) {
	const [expanded, setExpanded] = useState<string | null>(null);
	const [deleting, setDeleting] = useState<ConfigResource | null>(null);
	const deleteResource = useDeleteConfigResource();
	const dangerousActionsVisible = useHybridFileWriteOverrideKeys();

	useEffect(() => {
		if (!dangerousActionsVisible && deleting) setDeleting(null);
	}, [dangerousActionsVisible, deleting]);

	return (
		<>
			<Panel>
				{deleteResource.isError ? (
					<StatusBanner state="bad" title={tr('tools.rawConfig.database.deleteFailed')}>
						{deleteResource.error.message}
					</StatusBanner>
				) : null}
				{props.loading ? (
					<StatusBanner state="loading" title={tr('tools.rawConfig.database.loading')} />
				) : props.error ? (
					<StatusBanner state="bad" title={tr('tools.rawConfig.database.unavailable')}>
						{props.error}
					</StatusBanner>
				) : props.resources.length === 0 ? (
					<StatusBanner state="info" title={tr('tools.rawConfig.database.empty')} />
				) : (
					<Table
						className="raw-config-resource-table"
						size="small"
						rowKey={resourceKey}
						dataSource={props.resources}
						pagination={false}
						tableLayout="fixed"
						expandable={{
							showExpandColumn: false,
							expandedRowKeys: expanded ? [expanded] : [],
							expandedRowRender: resource => <JsonBlock value={redactedResourceValue(resource)} />
						}}
						columns={[
							{
								title: tr('tools.rawConfig.database.columns.kind'),
								dataIndex: 'kind',
								width: '22%',
								render: (kind: string) => <code>{kind}</code>
							},
							{
								title: tr('tools.rawConfig.database.columns.id'),
								dataIndex: 'id',
								width: '22%',
								render: (id: string) => <code>{id}</code>
							},
							{
								title: tr('tools.rawConfig.database.columns.revision'),
								dataIndex: 'revision',
								width: '10%',
								render: (revision?: number) => revision ?? '—'
							},
							{
								title: tr('tools.rawConfig.database.columns.updated'),
								dataIndex: 'updatedAt',
								width: '28%',
								render: (updatedAt?: string) =>
									updatedAt ? new Date(updatedAt).toLocaleString(currentLanguage()) : '—'
							},
							{
								title: tr('tools.rawConfig.database.columns.value'),
								key: 'value',
								render: (_, resource) => {
									const key = resourceKey(resource);
									const open = expanded === key;
									const deleteLabel = tr('tools.rawConfig.database.deleteResource');
									return (
										<div className="button-row compact">
											<Button
												size="small"
												aria-expanded={open}
												onClick={() => setExpanded(open ? null : key)}
											>
												{open
													? tr('tools.rawConfig.database.hideJson')
													: tr('tools.rawConfig.database.viewJson')}
											</Button>
											{dangerousActionsVisible ? (
												<Tooltip content={deleteLabel}>
													<Button
														danger
														size="small"
														aria-label={deleteLabel}
														icon={<Trash2 size={15} />}
														onClick={() => setDeleting(resource)}
													/>
												</Tooltip>
											) : null}
										</div>
									);
								}
							}
						]}
					/>
				)}
			</Panel>
			{deleting ? (
				<ConfirmDialog
					title={tr('tools.rawConfig.database.deleteConfirmTitle')}
					destructive
					confirmLabel={tr('tools.rawConfig.database.deleteConfirmAction')}
					confirmDisabled={deleteResource.isPending || !dangerousActionsVisible}
					onCancel={() => setDeleting(null)}
					onConfirm={() => {
						if (!dangerousActionsVisible) return;
						const key = resourceKey(deleting);
						deleteResource.mutate(
							{ kind: deleting.kind, id: deleting.id, row: deleting },
							{
								onSuccess: () => {
									if (expanded === key) setExpanded(null);
									setDeleting(null);
								}
							}
						);
					}}
				>
					<p>
						{renderStrongTokens(
							tr('tools.rawConfig.database.deleteConfirmBody', {
								kind: '[[kind]]',
								id: '[[id]]'
							}),
							{ kind: deleting.kind, id: deleting.id }
						)}
					</p>
				</ConfirmDialog>
			) : null}
		</>
	);
}

function renderStrongTokens(text: string, values: Record<string, string>) {
	const parts = text.split(/(\[\[[a-zA-Z0-9_]+\]\])/g).filter(Boolean);
	const keys = contentKeys(parts);
	return parts.map((part, index) => {
		const match = /^\[\[([a-zA-Z0-9_]+)\]\]$/.exec(part);
		if (match && Object.hasOwn(values, match[1])) {
			return <strong key={keys[index]}>{values[match[1]]}</strong>;
		}
		return <Fragment key={keys[index]}>{part}</Fragment>;
	});
}

function resourceKey(resource: ConfigResource) {
	return `${resource.kind}:${resource.id}`;
}

function redactedResourceValue(resource: ConfigResource) {
	if (resource.kind !== 'llm.apiKey') return resource.value;
	const value = structuredClone(resource.value) as Record<string, unknown>;
	if (typeof value.key === 'string') value.key = maskKey(value.key);
	if (typeof value.keyHash === 'string') value.keyHash = maskKey(value.keyHash);
	return value;
}

function downloadConfig(value: string) {
	const blob = new Blob([value.endsWith('\n') ? value : `${value}\n`], {
		type: 'application/yaml;charset=utf-8'
	});
	const url = URL.createObjectURL(blob);
	const anchor = document.createElement('a');
	anchor.href = url;
	anchor.download = 'agentgateway-config.yaml';
	anchor.click();
	URL.revokeObjectURL(url);
}
