import Editor from '@monaco-editor/react';
import { Button, Tag } from 'antd';
import { Braces, Pencil, Plus, Save, Trash2 } from 'lucide-react';
import type * as Monaco from 'monaco-editor';
import { useState } from 'react';

import { celEditorOptions, celLanguage, configureCelMonaco } from '@/celMonaco';
import { LostFieldsWarning, useMergedEdits, useRowKeys } from '@/components/EditorContracts';
import { EnumSelector, type EnumSelectorOption } from '@/components/EnumSelector';
import { ButtonLink, EmptyState, StatusBanner } from '@/components/Primitives';
import { tr } from '@/i18n';
import { monacoTheme } from '@/monacoWorkers';
import type { AuthorizationDraft } from '@/policies/types';
import { useTheme } from '@/theme';

type RuleEffect = 'allow' | 'deny' | 'require';
type AuthzRule = {
	effect: RuleEffect;
	expression: string;
};

const defaultNewRule = 'request.path.startsWith("/v1/")';
const celPlaygroundExpressionKey = 'agw.cel.pendingExpression';
const effectColor: Record<RuleEffect, string | undefined> = {
	allow: 'success',
	deny: 'error',
	require: undefined
};

function getEffectOptions(): Array<EnumSelectorOption<RuleEffect>> {
	return [
		{
			value: 'allow',
			label: tr('policies.authorization.effectAllow'),
			description: tr('policies.authorization.effectAllowDescription')
		},
		{
			value: 'deny',
			label: tr('policies.authorization.effectDeny'),
			description: tr('policies.authorization.effectDenyDescription')
		},
		{
			value: 'require',
			label: tr('policies.authorization.effectRequire'),
			description: tr('policies.authorization.effectRequireDescription')
		}
	];
}

function effectTagLabel(effect: RuleEffect) {
	if (effect === 'allow') return tr('policies.authorization.effectTagAllow');
	if (effect === 'deny') return tr('policies.authorization.effectTagDeny');
	return tr('policies.authorization.effectTagRequire');
}

export function AuthorizationPolicyEditor(props: {
	formId?: string;
	authorization: AuthorizationDraft | null | undefined;
	newRuleExpression?: string;
	saving: boolean;
	onSave: (authorization: AuthorizationDraft) => void;
}) {
	const { theme } = useTheme();
	const [rules, setRules] = useState<AuthzRule[]>(() => initialRules(props.authorization));
	const [editingIndex, setEditingIndex] = useState<number | null>(() => (rules.length ? 0 : null));
	const [errors, setErrors] = useState<Record<number, string>>({});
	const [summaryError, setSummaryError] = useState<string | null>(null);
	const merged = useMergedEdits(props.authorization, buildAuthorization(rules));
	const rows = useRowKeys(rules.length);

	function addRule() {
		setRules(current => [
			...current,
			{
				effect: 'allow',
				expression: props.newRuleExpression ?? defaultNewRule
			}
		]);
		setEditingIndex(rules.length);
		setSummaryError(null);
	}

	function updateRule(index: number, value: string) {
		setRules(current =>
			current.map((rule, ruleIndex) =>
				ruleIndex === index ? { ...rule, expression: value } : rule
			)
		);
		clearRuleError(index);
	}

	function updateEffect(index: number, effect: RuleEffect) {
		setRules(current =>
			current.map((rule, ruleIndex) => (ruleIndex === index ? { ...rule, effect } : rule))
		);
		clearRuleError(index);
	}

	function clearRuleError(index: number) {
		setErrors(current => {
			if (!current[index]) return current;
			const next = { ...current };
			delete next[index];
			return next;
		});
		setSummaryError(null);
	}

	function removeRule(index: number) {
		rows.remove(index);
		setRules(current => current.filter((_, ruleIndex) => ruleIndex !== index));
		setErrors(current => remapErrorsAfterDelete(current, index));
		setEditingIndex(current => {
			if (current === null) return null;
			if (current === index) return null;
			return current > index ? current - 1 : current;
		});
		setSummaryError(null);
	}

	function save() {
		const validationErrors = validateRules(rules);
		setErrors(validationErrors);
		if (Object.keys(validationErrors).length) {
			setEditingIndex(Number(Object.keys(validationErrors)[0]));
			setSummaryError(tr('policies.authorization.fixHighlightedRules'));
			return;
		}
		setSummaryError(null);
		props.onSave(merged.value);
	}

	const effectOptions = getEffectOptions();

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				save();
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<div className="authz-rule-toolbar">
				<div>
					<strong>{tr('policies.summary.ruleCount', { count: rules.length })}</strong>
					<small>{tr('policies.authorization.ruleGroupHint')}</small>
				</div>
				<Button icon={<Plus size={16} />} onClick={addRule}>
					{tr('policies.authorization.addRule')}
				</Button>
			</div>

			{rules.length === 0 ? (
				<EmptyState
					title={tr('policies.authorization.emptyTitle')}
					description={tr('policies.authorization.emptyDescription')}
					action={
						<Button type="primary" icon={<Plus size={16} />} onClick={addRule}>
							{tr('policies.authorization.addRule')}
						</Button>
					}
				/>
			) : (
				<div className="authz-rule-list">
					{rules.map((rule, index) => {
						const editing = editingIndex === index;
						return (
							<section
								className={errors[index] ? 'authz-rule-card invalid' : 'authz-rule-card'}
								key={rows.keys[index]}
							>
								<div className="authz-rule-header">
									<div>
										<div className="authz-rule-title">
											<strong>
												{tr('policies.authorization.ruleTitle', { index: index + 1 })}
											</strong>
											<Tag
												className={`authz-effect ${rule.effect}`}
												color={effectColor[rule.effect]}
											>
												{effectTagLabel(rule.effect)}
											</Tag>
										</div>
										{!editing ? (
											<code>
												{rule.expression.trim() || tr('policies.authorization.emptyRule')}
											</code>
										) : null}
									</div>
									<div className="row-actions">
										<div className="authz-effect-select">
											<EnumSelector
												ariaLabel={tr('policies.authorization.ruleEffectAriaLabel', {
													index: index + 1
												})}
												value={rule.effect}
												options={effectOptions}
												onChange={value => updateEffect(index, value)}
											/>
										</div>
										<Button
											className="table-action"
											size="small"
											icon={<Pencil size={14} />}
											onClick={() => setEditingIndex(editing ? null : index)}
										>
											{editing ? tr('policies.authorization.done') : tr('common.edit')}
										</Button>
										<ButtonLink
											className="table-action"
											size="small"
											icon={<Braces size={14} />}
											to="/cel"
											onClick={() =>
												localStorage.setItem(celPlaygroundExpressionKey, rule.expression)
											}
										>
											{tr('policies.authorization.playground')}
										</ButtonLink>
										<Button
											className="table-action danger"
											size="small"
											icon={<Trash2 size={14} />}
											onClick={() => removeRule(index)}
										>
											{tr('common.delete')}
										</Button>
									</div>
								</div>
								{editing ? (
									<div className={errors[index] ? 'editor-wrap mini invalid' : 'editor-wrap mini'}>
										<Editor
											beforeMount={configureCelMonaco}
											language={celLanguage}
											theme={monacoTheme(theme)}
											value={rule.expression}
											onChange={value => updateRule(index, value ?? '')}
											onMount={configureMiniEditor}
											options={{
												...celEditorOptions,
												lineNumbers: 'off',
												wordWrap: 'on'
											}}
										/>
									</div>
								) : null}
								{errors[index] ? <small className="field-error">{errors[index]}</small> : null}
							</section>
						);
					})}
				</div>
			)}

			{summaryError ? (
				<StatusBanner state="bad" title={tr('policies.authorization.invalidTitle')}>
					{summaryError}
				</StatusBanner>
			) : null}
			{!props.formId ? (
				<Button type="primary" htmlType="submit" icon={<Save size={16} />} disabled={props.saving}>
					{tr('policies.authorization.applyAuthorization')}
				</Button>
			) : null}
		</form>
	);
}

export function pendingCelExpression() {
	const expression = localStorage.getItem(celPlaygroundExpressionKey);
	if (expression !== null) localStorage.removeItem(celPlaygroundExpressionKey);
	return expression;
}

function configureMiniEditor(editor: Monaco.editor.IStandaloneCodeEditor) {
	editor.focus();
}

function initialRules(authorization: AuthorizationDraft | null | undefined): AuthzRule[] {
	if (!authorization || typeof authorization !== 'object') return [];
	const loose = authorization as {
		rules?:
			| Array<string | { allow?: string; deny?: string; require?: string }>
			| { allow?: string[]; deny?: string[]; require?: string[] };
	};
	if (Array.isArray(loose.rules)) {
		return loose.rules.map(rule => {
			if (typeof rule === 'string') return { effect: 'allow', expression: rule };
			if (rule.deny !== undefined) return { effect: 'deny', expression: rule.deny };
			if (rule.require !== undefined) return { effect: 'require', expression: rule.require };
			return { effect: 'allow', expression: rule.allow ?? '' };
		});
	}
	const grouped = loose.rules && typeof loose.rules === 'object' ? loose.rules : {};
	return [
		...(grouped.deny ?? []).map(expression => ({
			effect: 'deny' as const,
			expression
		})),
		...(grouped.allow ?? []).map(expression => ({
			effect: 'allow' as const,
			expression
		})),
		...(grouped.require ?? []).map(expression => ({
			effect: 'require' as const,
			expression
		}))
	];
}

function buildAuthorization(rules: AuthzRule[]): AuthorizationDraft {
	return {
		rules: rules
			.map(rule => ({
				effect: rule.effect,
				expression: rule.expression.trim()
			}))
			.filter(rule => rule.expression)
			.map(rule => ({ [rule.effect]: rule.expression }))
	};
}

function validateRules(rules: AuthzRule[]) {
	const errors: Record<number, string> = {};
	if (rules.length === 0) {
		errors[0] = tr('policies.authorization.atLeastOneRule');
		return errors;
	}
	const seen = new Set<string>();
	rules.forEach((rule, index) => {
		const trimmed = rule.expression.trim();
		if (!trimmed) {
			errors[index] = tr('policies.authorization.ruleExpressionRequired');
			return;
		}
		if (seen.has(trimmed)) {
			errors[index] = tr('policies.authorization.duplicateRuleExpression');
			return;
		}
		seen.add(trimmed);
	});
	return errors;
}

function remapErrorsAfterDelete(errors: Record<number, string>, deletedIndex: number) {
	const next: Record<number, string> = {};
	Object.entries(errors).forEach(([key, value]) => {
		const index = Number(key);
		if (index < deletedIndex) next[index] = value;
		if (index > deletedIndex) next[index - 1] = value;
	});
	return next;
}
