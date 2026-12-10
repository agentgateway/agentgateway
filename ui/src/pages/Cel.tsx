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
import { tr } from '@/i18n';
import { monacoTheme } from '@/monacoWorkers';
import sampleContext from '@/pages/celSampleContext.json';
import { pendingCelExpression } from '@/policies/AuthorizationPolicyEditor';
import { useTheme } from '@/theme';

export function CelPage() {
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
			setError(err instanceof Error ? err.message : tr('tools.cel.evaluationFailed'));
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
				title={tr('nav.celPlayground')}
				description={tr('tools.cel.description')}
				actions={
					<>
						<Button
							href="https://agentgateway.dev/docs/standalone/latest/reference/cel/"
							rel="noreferrer"
							target="_blank"
							icon={<ExternalLink size={16} />}
						>
							{tr('tools.cel.reference')}
						</Button>
						<Button type="primary" loading={loading} icon={<Play size={16} />} onClick={run}>
							{tr('tools.cel.evaluate')}
						</Button>
					</>
				}
			/>
			{error ? (
				<StatusBanner state="bad" title={tr('tools.cel.errorTitle')}>
					{error}
				</StatusBanner>
			) : null}
			<section className="two-column wide-left">
				<Panel>
					<FieldGroup label={tr('tools.cel.expression')}>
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
					<FieldGroup label={tr('tools.cel.requestContextYaml')}>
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
						<h3>{tr('tools.cel.result')}</h3>
						<p>{tr('tools.cel.resultDescription')}</p>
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
