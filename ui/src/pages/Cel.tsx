import Editor from '@monaco-editor/react';
import { Button } from 'antd';
import { dump, load } from 'js-yaml';
import { ExternalLink, Play } from 'lucide-react';
import type * as Monaco from 'monaco-editor';
import { useCallback, useEffect, useRef, useState } from 'react';

import { evaluateCel } from '@/api/celApi';
import { celEditorOptions, celLanguage, configureCelMonaco } from '@/celMonaco';
import { FieldGroup, PageHeader, Panel, StatusBanner, YamlBlock } from '@/components/Primitives';
import { configureConfigYamlMonaco } from '@/configMonaco';
import { useLocale } from '@/i18n';
import { monacoTheme } from '@/monacoWorkers';
import sampleContext from '@/pages/celSampleContext.json';
import { pendingCelExpression } from '@/policies/AuthorizationPolicyEditor';
import { useTheme } from '@/theme';

export function CelPage() {
	const { t } = useLocale();
	const { theme } = useTheme();
	const [expression, setExpression] = useState(
		() => pendingCelExpression() ?? 'request.path.startsWith("/v1/") && metadata.tier == "prod"'
	);
	const [context, setContext] = useState(dump(sampleContext));
	const [result, setResult] = useState<unknown>(null);
	const [hasResult, setHasResult] = useState(false);
	const [error, setError] = useState<string | null>(null);
	const [loading, setLoading] = useState(false);
	const runRef = useRef<() => void>(() => {});

	const run = useCallback(async () => {
		if (loading) return;
		setLoading(true);
		setError(null);
		try {
			const data = context.trim() ? load(context) : {};
			const response = await evaluateCel(expression, data);
			if (response.error) setError(response.error);
			setResult(response.result);
			setHasResult(true);
		} catch (err) {
			setError(err instanceof Error ? err.message : 'Evaluation failed');
		} finally {
			setLoading(false);
		}
	}, [context, expression, loading]);

	useEffect(() => {
		runRef.current = () => {
			void run();
		};
	}, [run]);

	function registerRunShortcut(editor: Monaco.editor.IStandaloneCodeEditor, monaco: typeof Monaco) {
		editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.Enter, () => runRef.current());
	}

	return (
		<div className="page-stack">
			<PageHeader
				title={t('CEL Playground')}
				description={t('Evaluate policy expressions against a sample or custom request.')}
				actions={
					<>
						<Button
							href="https://agentgateway.dev/docs/standalone/latest/reference/cel/"
							rel="noreferrer"
							target="_blank"
							icon={<ExternalLink size={16} />}
						>
							{t('CEL reference')}
						</Button>
						<Button type="primary" loading={loading} icon={<Play size={16} />} onClick={run}>
							{t('Evaluate')}
						</Button>
					</>
				}
			/>
			{error ? (
				<StatusBanner state="bad" title={t('CEL error')}>
					{error}
				</StatusBanner>
			) : null}
			<section className="two-column wide-left">
				<Panel>
					<FieldGroup label={t('Expression')}>
						<div className="editor-wrap short">
							<Editor
								beforeMount={configureCelMonaco}
								language={celLanguage}
								theme={monacoTheme(theme)}
								value={expression}
								onChange={value => setExpression(value ?? '')}
								onMount={registerRunShortcut}
								options={{
									...celEditorOptions,
									lineNumbers: 'off'
								}}
							/>
						</div>
					</FieldGroup>
					<FieldGroup label={t('Request context YAML')}>
						<div className="editor-wrap">
							<Editor
								beforeMount={configureConfigYamlMonaco}
								language="yaml"
								path="cel-request-context.yaml"
								theme={monacoTheme(theme)}
								value={context}
								onChange={value => setContext(value ?? '')}
								onMount={registerRunShortcut}
								options={{
									minimap: { enabled: false },
									fontSize: 13,
									renderLineHighlight: 'none',
									scrollBeyondLastLine: false,
									copyWithSyntaxHighlighting: false
								}}
							/>
						</div>
					</FieldGroup>
				</Panel>
				<Panel>
					<div className="section-heading">
						<h3>{t('Result')}</h3>
						<p>{t('YAML value returned by CEL evaluation.')}</p>
					</div>
					{hasResult ? <YamlBlock value={result ?? null} /> : null}
				</Panel>
			</section>
		</div>
	);
}

declare global {
	interface Window {
		monaco?: typeof import('monaco-editor');
	}
}
