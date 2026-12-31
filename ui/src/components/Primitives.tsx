import { createLink } from '@tanstack/react-router';
import {
	Alert,
	Drawer as AntDrawer,
	Tooltip as AntTooltip,
	Button,
	Empty,
	Modal,
	Segmented,
	Select
} from 'antd';
import { dump } from 'js-yaml';
import {
	AlertTriangle,
	ArrowLeft,
	CheckCircle2,
	ChevronDown,
	Code,
	HelpCircle,
	Info,
	Loader2,
	X,
	XCircle
} from 'lucide-react';
import type {
	ComponentProps,
	ReactElement,
	KeyboardEvent as ReactKeyboardEvent,
	MouseEvent as ReactMouseEvent,
	ReactNode,
	SyntheticEvent
} from 'react';
import {
	cloneElement,
	createContext,
	useCallback,
	useContext,
	useEffect,
	useId,
	useLayoutEffect,
	useMemo,
	useRef,
	useState
} from 'react';

import { SchemaHelpPanel } from '@/components/SchemaHelpPanel';
import { parseSchemaYamlEditorValue, SchemaYamlEditor } from '@/components/SchemaYamlEditor';
import {
	type ConfigValueError,
	configSchemaNode,
	configValueError,
	configValueErrors,
	schemaRequires
} from '@/configValidation';
import { contentKeys } from '@/contentKeys';
import { isRecord } from '@/policies/policyUtils';
import { useSchemaHelp } from '@/schemaHelp';

// antd marks select search inputs autocomplete="new-password", which opens browser and
// password manager suggestions on every searchable dropdown.
function NoAutofillInput(props: ComponentProps<'input'>) {
	return <input {...props} autoComplete="off" />;
}
export const selectComponents = { input: NoAutofillInput };

// Router link styled as an antd Button. It drops `type`, so use `color="primary" variant="solid"`.
export const ButtonLink = createLink(Button);

// Lets a drawer's form edit its value as raw YAML instead.
export type DrawerRaw = {
	// Config schema node for the value, such as ['$defs', 'LocalLLMVirtualModel'].
	// Only edits valid against it reach the form.
	schemaPath: string[];
	// The form's current value, or undefined while the form is invalid.
	value: () => unknown;
	// Raw mode opened with `value`.
	onOpen?: (value: unknown) => void;
	// Each valid raw edit. The form reloads from the last one when raw mode closes.
	onChange: (value: unknown) => void;
	// The value of a blank form. Clearing the raw text loads it, so the form can
	// start over.
	empty?: unknown;
	// The value checked against `schemaPath`, for a saved value that may omit
	// fields the schema requires.
	validationValue?: (value: unknown) => unknown;
};

// Provided by a drawer with raw mode; pins it to raw with a reason.
export const PinRawContext = createContext<((reason: string) => void) | null>(null);

// Checks a drawer's form value against its config schema before saving: false
// (with the errors shown on the form) when it is invalid.
export const DrawerCheckContext = createContext<(() => boolean) | null>(null);

// Marks the enclosing drawer as changed, for edits its own change tracking does
// not see, such as a save in a nested drawer.
export const DrawerChangedContext = createContext<(() => void) | null>(null);

// A button that stays focusable while disabled, so keyboard users reach its reason.
export function ReasonButton({
	disabled,
	reason,
	tooltip,
	tooltipSide,
	className,
	onClick,
	...props
}: ComponentProps<typeof Button> & {
	// Shown and announced while disabled.
	reason?: string;
	// Shown while enabled.
	tooltip?: ReactNode;
	tooltipSide?: 'top' | 'right' | 'bottom' | 'left';
}) {
	const reasonId = useId();
	const described = Boolean(disabled && reason);
	// Without a reason there is nothing to announce, so use native disabled.
	if (disabled && !reason) {
		const native = <Button {...props} className={className} disabled />;
		return tooltip ? (
			<Tooltip content={tooltip} side={tooltipSide}>
				{native}
			</Tooltip>
		) : (
			native
		);
	}
	const button = (
		<Button
			{...props}
			aria-disabled={disabled || undefined}
			aria-describedby={described ? reasonId : undefined}
			className={[className, disabled && 'ant-btn-disabled'].filter(Boolean).join(' ') || undefined}
			onClick={event => {
				if (!disabled) onClick?.(event);
			}}
		/>
	);
	if (!reason && !tooltip) return button;
	return (
		<Tooltip content={disabled && reason ? reason : tooltip} side={tooltipSide}>
			{button}
			{described ? (
				<span id={reasonId} className="visually-hidden">
					{reason}
				</span>
			) : null}
		</Tooltip>
	);
}

// A drawer footer's primary button, which checks the form first (see
// DrawerCheckContext).
export function DrawerSaveButton(props: {
	disabled?: boolean;
	reason?: string;
	onClick: () => void;
	children: ReactNode;
}) {
	const check = useContext(DrawerCheckContext);
	return (
		<ReasonButton
			type="primary"
			disabled={props.disabled}
			reason={props.reason}
			// Footers sit at the window's right edge.
			tooltipSide="left"
			onClick={() => {
				if (!check || check()) props.onClick();
			}}
		>
			{props.children}
		</ReasonButton>
	);
}

type FormField = {
	element: HTMLElement;
	path?: string;
	missing?: boolean;
	reveal: () => void;
};

const RevealContext = createContext(() => {});

export function RevealFields(props: { onReveal: () => void; children: ReactNode }) {
	const revealParent = useContext(RevealContext);
	return (
		<RevealContext.Provider
			value={() => {
				revealParent();
				props.onReveal();
			}}
		>
			{props.children}
		</RevealContext.Provider>
	);
}

function revealFirst(fields: Set<FormField>, errors: ConfigValueError[] = []) {
	let first: FormField | undefined;
	for (const field of fields) {
		const path = field.path;
		if (!field.missing && !(path && errors.some(error => pathsOverlap(error.path, path)))) continue;
		if (
			!first ||
			first.element.compareDocumentPosition(field.element) & Node.DOCUMENT_POSITION_PRECEDING
		)
			first = field;
	}
	if (!first) return false;
	first.reveal();
	const element = first.element;
	requestAnimationFrame(() => element.scrollIntoView({ block: 'nearest' }));
	return true;
}

const FieldErrorsContext = createContext<{
	schemaPath: string[];
	// Errors for the current value once a save was attempted; null before.
	errors: (stepChecked?: boolean) => ConfigValueError[] | null;
	reset: () => void;
	fields: Set<FormField>;
} | null>(null);

export function useResetDrawerValidation() {
	const drawer = useContext(FieldErrorsContext);
	const step = useContext(StepFieldsContext);
	return () => {
		drawer?.reset();
		for (let scope = step; scope; scope = scope.parent) scope.reset();
	};
}

// Forms hold unset text fields as '' (or whitespace), which the schema would
// accept as set. Only the check sees this; the saved value is unchanged.
function withoutEmptyStrings(value: unknown): unknown {
	if (Array.isArray(value)) return value.map(withoutEmptyStrings);
	if (!value || typeof value !== 'object') return value;
	return Object.fromEntries(
		Object.entries(value).flatMap(([key, item]) => {
			if (typeof item === 'string' && !item.trim()) return [];
			// Header and query matches can explicitly match an empty string.
			if (key === 'value' && isRecord(item) && ('exact' in item || 'regex' in item))
				return [[key, item]];
			return [[key, withoutEmptyStrings(item)]];
		})
	);
}

function pathsOverlap(error: string, field: string) {
	return (
		error !== '' &&
		(error === field || error.startsWith(`${field}.`) || field.startsWith(`${error}.`))
	);
}

// Check just the current step without triggering errors elsewhere in the drawer.
type StepValidation = {
	fields: Set<FormField>;
	checked: boolean;
	reset: () => void;
	parent: StepValidation | null;
};
const StepFieldsContext = createContext<StepValidation | null>(null);

export function StepFields(props: {
	children: ReactNode;
	last?: boolean;
	onComplete: () => void;
	actionClassName?: string;
	actionLabel?: string;
}) {
	const parent = useContext(StepFieldsContext);
	const drawer = useContext(FieldErrorsContext);
	const [fields] = useState(() => new Set<FormField>());
	const [checked, setChecked] = useState(false);
	return (
		<StepFieldsContext.Provider
			value={{
				fields,
				checked: checked || !!parent?.checked,
				reset: () => setChecked(false),
				parent
			}}
		>
			{props.children}
			{/* The enclosing step's action covers a nested last step. */}
			{!(props.last && parent) && (
				<div className={props.actionClassName}>
					<Button
						type="primary"
						htmlType="button"
						onClick={() => {
							if (revealFirst(fields, drawer?.errors(true) ?? [])) {
								setChecked(true);
								return;
							}
							setChecked(false);
							props.onComplete();
						}}
					>
						{props.actionLabel ?? (props.last ? 'Done' : 'Continue')}
					</Button>
				</div>
			)}
		</StepFieldsContext.Provider>
	);
}

function useFieldError<T extends HTMLElement>(
	path: string | undefined,
	missing: boolean | undefined
) {
	const context = useContext(FieldErrorsContext);
	const step = useContext(StepFieldsContext);
	const ref = useRef<T>(null);
	const reveal = useContext(RevealContext);
	useLayoutEffect(() => {
		if (!context || !ref.current || (!missing && !path)) return;
		const field = { element: ref.current, missing, path, reveal };
		context.fields.add(field);
		for (let scope = step; scope; scope = scope.parent) scope.fields.add(field);
		return () => {
			context.fields.delete(field);
			for (let scope = step; scope; scope = scope.parent) scope.fields.delete(field);
		};
	}, [context, step, missing, path, reveal]);
	if (!context) return { ref, required: false, error: undefined };
	const errors = context.errors(step?.checked);
	return {
		ref,
		required: missing !== undefined || (path ? schemaRequires(context.schemaPath, path) : false),
		error:
			(path ? errors?.find(error => pathsOverlap(error.path, path))?.message : undefined) ??
			((errors || step?.checked) && missing ? 'Required' : undefined)
	};
}

export function PageHeader(props: { title: string; description?: string; actions?: ReactNode }) {
	return (
		<div className="page-header">
			<div>
				<h2>{props.title}</h2>
				{props.description ? <p>{props.description}</p> : null}
			</div>
			{props.actions ? <div className="page-actions">{props.actions}</div> : null}
		</div>
	);
}

export function Panel(props: { children: ReactNode; className?: string; id?: string }) {
	return (
		<section id={props.id} className={props.className ? `panel ${props.className}` : 'panel'}>
			{props.children}
		</section>
	);
}

export function useDismissiblePopover<T extends HTMLElement>(open: boolean, onClose: () => void) {
	const ref = useRef<T>(null);

	useEffect(() => {
		if (!open) return;
		function onPointerDown(event: PointerEvent) {
			if (!ref.current?.contains(event.target as Node)) onClose();
		}
		function onKeyDown(event: KeyboardEvent) {
			if (event.key === 'Escape') onClose();
		}
		document.addEventListener('pointerdown', onPointerDown);
		document.addEventListener('keydown', onKeyDown);
		return () => {
			document.removeEventListener('pointerdown', onPointerDown);
			document.removeEventListener('keydown', onKeyDown);
		};
	}, [open, onClose]);

	return ref;
}

type DropdownOption = {
	value: string;
	label: ReactNode;
	description?: ReactNode;
	icon?: ReactNode;
	searchText?: string;
};

export function Dropdown(props: {
	value: string;
	options: DropdownOption[];
	onChange: (value: string) => void;
	id?: string;
	ariaLabel: string;
	placeholder?: ReactNode;
	searchable?: boolean;
	className?: string;
	allowEmpty?: boolean;
	disabled?: boolean;
}) {
	const selected =
		props.options.find(option => option.value === props.value) ??
		(props.allowEmpty ? undefined : props.options[0]);
	const byValue = useMemo(
		() => new Map(props.options.map(option => [option.value, option])),
		[props.options]
	);
	return (
		<Select
			components={selectComponents}
			className={['custom-select', props.className].filter(Boolean).join(' ')}
			id={props.id}
			aria-label={props.ariaLabel}
			value={selected?.value}
			disabled={props.disabled}
			placeholder={props.placeholder ?? 'No options'}
			options={props.options.map(option => ({ value: option.value, label: option.label }))}
			showSearch={
				props.searchable
					? {
							filterOption: (input, option) =>
								optionSearchText(
									byValue.get(String(option?.value)) ?? { value: '', label: '' }
								).includes(input.trim().toLowerCase())
						}
					: false
			}
			suffixIcon={<ChevronDown size={16} />}
			classNames={{ popup: { root: 'custom-select-menu' } }}
			popupMatchSelectWidth={false}
			// The old menu capped at 280px including its padding and border.
			listHeight={270}
			// Opens without the slide; theme motion: false still runs one hidden frame.
			transitionName=""
			labelRender={item => {
				const option = byValue.get(String(item.value));
				return option ? <DropdownOptionContent option={option} /> : item.label;
			}}
			optionRender={item => {
				const option = byValue.get(String(item.value));
				return option ? <DropdownOptionContent option={option} showDescription /> : item.label;
			}}
			notFoundContent="No matches"
			onChange={value => props.onChange(value)}
		/>
	);
}

function DropdownOptionContent(props: {
	option: { label: ReactNode; description?: ReactNode; icon?: ReactNode };
	showDescription?: boolean;
}) {
	return (
		<span className="custom-select-value">
			{props.option.icon}
			<span className="custom-select-copy">
				<span>{props.option.label}</span>
				{props.showDescription && props.option.description ? (
					<small>{props.option.description}</small>
				) : null}
			</span>
		</span>
	);
}

function optionSearchText(option: {
	value: string;
	label: ReactNode;
	description?: ReactNode;
	searchText?: string;
}) {
	const label =
		typeof option.label === 'string' || typeof option.label === 'number'
			? String(option.label)
			: '';
	const description =
		typeof option.description === 'string' || typeof option.description === 'number'
			? String(option.description)
			: '';
	return `${option.searchText ?? ''} ${option.value} ${label} ${description}`.toLowerCase();
}

export function SegmentedControl<T extends string>(props: {
	value: T;
	options: Array<{ value: T; label: ReactNode; description?: ReactNode }>;
	onChange: (value: T) => void;
	ariaLabel: string;
	className?: string;
}) {
	return (
		<Segmented<T>
			block
			className={['segmented-buttons', props.className].filter(Boolean).join(' ')}
			aria-label={props.ariaLabel}
			value={props.value}
			onChange={props.onChange}
			options={props.options.map(option => ({
				value: option.value,
				label: (
					<span className="segmented-option">
						<span>{option.label}</span>
						{option.description ? <small>{option.description}</small> : null}
					</span>
				)
			}))}
		/>
	);
}

export function Tooltip(props: {
	focusable?: boolean;
	content: ReactNode;
	children: ReactNode;
	side?: 'top' | 'right' | 'bottom' | 'left';
}) {
	const [hovered, setHovered] = useState(false);
	const [focused, setFocused] = useState(false);
	const wrapRef = useRef<HTMLSpanElement>(null);
	// Only keyboard focus opens it; a dialog handing focus back after a click should not.
	useEffect(() => {
		const wrap = wrapRef.current;
		if (!wrap) return;
		const onFocus = (event: FocusEvent) =>
			setFocused((event.target as HTMLElement).matches(':focus-visible'));
		const onBlur = () => setFocused(false);
		// A button focused by mouse becomes focus-visible on its first key press.
		const onKey = (event: KeyboardEvent) => {
			if (event.key !== 'Escape' && (event.target as HTMLElement).matches(':focus-visible')) {
				setFocused(true);
			}
		};
		wrap.addEventListener('focusin', onFocus);
		wrap.addEventListener('focusout', onBlur);
		wrap.addEventListener('keydown', onKey);
		return () => {
			wrap.removeEventListener('focusin', onFocus);
			wrap.removeEventListener('focusout', onBlur);
			wrap.removeEventListener('keydown', onKey);
		};
	}, []);
	return (
		<AntTooltip
			motion={{ motionName: '' }}
			title={formatTooltipContent(props.content)}
			placement={props.side ?? 'top'}
			arrow={false}
			trigger={['hover']}
			open={hovered || focused}
			onOpenChange={open => {
				setHovered(open);
				if (!open) setFocused(false);
			}}
		>
			<span
				ref={wrapRef}
				className="tooltip-wrap"
				tabIndex={props.focusable ? 0 : undefined}
				aria-description={
					props.focusable && typeof props.content === 'string' ? props.content : undefined
				}
			>
				{props.children}
			</span>
		</AntTooltip>
	);
}

function formatTooltipContent(content: ReactNode) {
	if (typeof content !== 'string') return content;
	const parts = content.split(/(`[^`]+`)/g);
	const keys = contentKeys(parts);
	return parts.map((part, index) => {
		if (part.startsWith('`') && part.endsWith('`') && part.length > 1) {
			return <code key={keys[index]}>{part.slice(1, -1)}</code>;
		}
		return <span key={keys[index]}>{part}</span>;
	});
}

function checkRaw(text: string, raw: DrawerRaw): { value?: unknown; error: string | null } {
	if (!text.trim() && 'empty' in raw) return { value: raw.empty, error: null };
	try {
		const value = parseSchemaYamlEditorValue(text);
		return {
			value,
			error: configValueError(raw.schemaPath, raw.validationValue?.(value) ?? value) || null
		};
	} catch (err) {
		return { error: err instanceof Error ? err.message : 'Invalid YAML' };
	}
}

export function Drawer(props: {
	title: string;
	children: ReactNode;
	footer?:
		| ReactNode
		| ((requestClose: () => void, dirty: boolean, markRawSaved: () => void) => ReactNode);
	headerActions?: ReactNode;
	onClose: () => void;
	// Nested drawers with onBack show a back button that returns to the drawer below.
	onBack?: () => void;
	backLabel?: string;
	variant?: 'default' | 'nested';
	dirty?: boolean;
	saving?: boolean;
	raw?: DrawerRaw;
	// Save errors, shown in form and raw mode alike.
	error?: string | null;
}) {
	const [rawText, setRawText] = useState<string | null>(null);
	const [rawPinned, setRawPinned] = useState<string | null>(null);
	// Raw mode was asked for while the form had no value to show.
	const [rawBlocked, setRawBlocked] = useState(false);
	// Raw edits can change fields an editor's own `dirty` check does not see.
	const [rawRevision, setRawRevision] = useState(0);
	const [savedRawRevision, setSavedRawRevision] = useState(0);
	const schemaHelp = useSchemaHelp();
	const rawRef = useRef(props.raw);
	rawRef.current = props.raw;
	const pinRaw = useCallback((reason: string) => {
		setRawPinned(reason);
		setRawText(
			text => text ?? dump(rawRef.current?.value() ?? {}, { noRefs: true, lineWidth: 100 })
		);
	}, []);

	function toggleRaw() {
		// Leaving raw drops any invalid text; the form holds the last valid value.
		if (rawText !== null) {
			setRawText(null);
			return;
		}
		const value = props.raw?.value();
		setRawBlocked(value === undefined);
		if (value === undefined) return;
		props.raw?.onOpen?.(value);
		setRawText(dump(value ?? {}, { noRefs: true, lineWidth: 100 }));
	}

	// Form fields that show errors for a path, which also pick the shape errors
	// are reported against (see configValueErrors).
	const fields = useRef(new Set<FormField>());
	const fieldPaths = useCallback(
		() => [
			...new Set(
				Array.from(fields.current, field => field.path).filter((path): path is string => !!path)
			)
		],
		[]
	);
	const lastErrors = useRef<{ value: unknown; errors: ConfigValueError[] } | null>(null);
	const [checked, setChecked] = useState(false);
	const formErrors = useCallback(() => {
		const raw = rawRef.current;
		if (!raw) return [];
		const value = raw.value();
		// No value: the editor's own validation reports why.
		if (value === undefined || value === null) return [];
		if (lastErrors.current?.value !== value) {
			lastErrors.current = {
				value,
				errors: configValueErrors(
					raw.schemaPath,
					withoutEmptyStrings(raw.validationValue?.(value) ?? value),
					fieldPaths()
				)
			};
		}
		return lastErrors.current.errors;
	}, [fieldPaths]);
	const schemaPathKey = props.raw?.schemaPath.join('/');
	const fieldErrors = useMemo(
		() =>
			schemaPathKey !== undefined && rawRef.current
				? {
						schemaPath: rawRef.current.schemaPath,
						errors: (stepChecked = false) => (checked || stepChecked ? formErrors() : null),
						reset: () => setChecked(false),
						fields: fields.current
					}
				: null,
		[checked, formErrors, schemaPathKey]
	);
	function check() {
		// Raw text is validated as it is edited.
		if (rawText !== null) return true;
		lastErrors.current = null;
		const errors = formErrors();
		const invalidField = revealFirst(fields.current, errors);
		const valid = !errors.length && !invalidField;
		setChecked(!valid);
		return valid;
	}
	const unshownErrors =
		checked && rawText === null
			? formErrors().filter(error => !fieldPaths().some(path => pathsOverlap(error.path, path)))
			: [];

	// Derived from the text, so the value raw mode opens with is checked too.
	const rawError = rawText !== null && props.raw ? checkRaw(rawText, props.raw).error : null;

	function editRaw(text: string) {
		setRawText(text);
		setRawRevision(revision => revision + 1);
		if (!props.raw) return;
		const checked = checkRaw(text, props.raw);
		if (checked.error) return;
		// The form may be able to show the new value; if not, it pins raw again.
		setRawPinned(null);
		props.raw.onChange(checked.value);
	}
	const [formChanged, setFormChanged] = useState(false);
	const markChanged = useCallback(() => setFormChanged(true), []);
	const [confirmClose, setConfirmClose] = useState(false);
	const dirty = (props.dirty ?? formChanged) || rawRevision !== savedRawRevision;

	// Closing and going back both ask before discarding edits.
	const pendingExit = useRef<(() => void) | null>(null);
	function requestExit(exit: () => void) {
		if (dirty && !props.saving) {
			pendingExit.current = exit;
			setConfirmClose(true);
		} else exit();
	}
	function requestClose() {
		requestExit(props.onClose);
	}

	useEffect(() => {
		if (!dirty || props.saving) return;
		function preventUnload(event: BeforeUnloadEvent) {
			event.preventDefault();
			event.returnValue = '';
		}
		window.addEventListener('beforeunload', preventUnload);
		return () => window.removeEventListener('beforeunload', preventUnload);
	}, [dirty, props.saving]);

	// Events from a nested drawer bubble here through its portal; they are not this form's edits.
	function ownEvent(event: SyntheticEvent<HTMLElement>) {
		return event.currentTarget.contains(event.target as Node);
	}

	function trackButtonChange(event: ReactMouseEvent<HTMLElement>) {
		const target = event.target as HTMLElement;
		// Select options, toggle buttons and number steppers change values without a change event.
		if (
			ownEvent(event) &&
			target.closest('[role="option"], [aria-pressed], .ant-input-number-action')
		) {
			setFormChanged(true);
		}
	}

	function trackKeyChange(event: ReactKeyboardEvent<HTMLElement>) {
		const target = event.target as HTMLElement;
		if (
			ownEvent(event) &&
			(event.key === 'ArrowUp' || event.key === 'ArrowDown') &&
			target.closest('.ant-input-number')
		) {
			setFormChanged(true);
		}
	}

	useRestoreFocus();

	// A nested drawer gets its own transparent mask, so outside clicks close only it.
	const nested = props.variant === 'nested';
	const onBack = nested ? props.onBack : undefined;
	// A back arrow replaces the close button; Escape and outside clicks go back one drawer.
	return (
		<>
			<AntDrawer
				open
				placement="right"
				size={760}
				push={false}
				mask={{ closable: true }}
				styles={nested ? { mask: { background: 'transparent' } } : undefined}
				keyboard={!confirmClose}
				closable={false}
				title={
					<div className="drawer-title">
						{onBack ? (
							<Tooltip content={props.backLabel ?? 'Back'}>
								<Button
									aria-label={props.backLabel ?? 'Back'}
									icon={<ArrowLeft size={17} />}
									onClick={() => requestExit(onBack)}
								/>
							</Tooltip>
						) : null}
						<h3>{props.title}</h3>
					</div>
				}
				onClose={onBack ? () => requestExit(onBack) : requestClose}
				classNames={{
					section: nested ? 'drawer nested' : 'drawer',
					header: 'drawer-header',
					body: 'drawer-body',
					footer: 'drawer-footer'
				}}
				extra={
					<div className="drawer-header-actions">
						{props.headerActions}
						{props.raw ? (
							<Tooltip content={rawPinned ?? 'Raw'}>
								<Button
									type={rawText === null ? 'default' : 'primary'}
									ghost={rawText !== null}
									aria-label="Raw"
									aria-pressed={rawText !== null}
									disabled={Boolean(rawPinned)}
									onClick={toggleRaw}
									icon={<Code size={17} />}
								/>
							</Tooltip>
						) : null}
						{onBack ? null : (
							<Tooltip content="Close">
								<Button aria-label="Close" onClick={requestClose} icon={<X size={17} />} />
							</Tooltip>
						)}
					</div>
				}
				footer={
					props.footer ? (
						// Invalid raw text has not reached the form, so saving now would save stale values.
						<fieldset className="drawer-footer-actions" disabled={Boolean(rawError)}>
							<DrawerCheckContext.Provider value={props.raw ? check : null}>
								{typeof props.footer === 'function'
									? props.footer(requestClose, dirty, () => setSavedRawRevision(rawRevision))
									: props.footer}
							</DrawerCheckContext.Provider>
						</fieldset>
					) : null
				}
			>
				<div
					className="drawer-content"
					onChangeCapture={event => {
						if (ownEvent(event)) setFormChanged(true);
					}}
					onClickCapture={trackButtonChange}
					onKeyDownCapture={trackKeyChange}
				>
					{props.raw && rawText !== null ? (
						<div className="policy-yaml-fallback">
							<SchemaHelpPanel schema={configSchemaNode(props.raw.schemaPath)} help={schemaHelp} />
							{rawError ? (
								<StatusBanner state="bad" title="Invalid configuration">
									{rawError}
								</StatusBanner>
							) : null}
							<SchemaYamlEditor
								className="policy-yaml-editor"
								invalid={Boolean(rawError)}
								path="agentgateway-drawer-raw.yaml"
								schema={configSchemaNode(props.raw.schemaPath) ?? {}}
								showLineNumbers={false}
								value={rawText}
								onChange={editRaw}
							/>
						</div>
					) : (
						<PinRawContext.Provider value={props.raw ? pinRaw : null}>
							<DrawerChangedContext.Provider value={markChanged}>
								<FieldErrorsContext.Provider value={fieldErrors}>
									{props.children}
								</FieldErrorsContext.Provider>
							</DrawerChangedContext.Provider>
						</PinRawContext.Provider>
					)}
					{rawBlocked && rawText === null ? (
						<StatusBanner state="warn" title="Raw mode is unavailable">
							Part of the form is not valid yet. Fix it to edit as raw YAML.
						</StatusBanner>
					) : null}
					{unshownErrors.length ? (
						<StatusBanner state="bad" title="Invalid configuration">
							{unshownErrors.map(error => (
								<div key={error.path}>
									{error.path ? <code>{error.path}</code> : null}
									{error.path ? ': ' : null}
									{error.message}
								</div>
							))}
						</StatusBanner>
					) : null}
					{props.error ? (
						<div className="drawer-save-error">
							<StatusBanner state="bad" title="Save failed">
								{props.error}
							</StatusBanner>
						</div>
					) : null}
				</div>
			</AntDrawer>
			{confirmClose ? (
				<ConfirmDialog
					title="Discard unsaved changes?"
					destructive
					confirmLabel="Discard changes"
					onCancel={() => setConfirmClose(false)}
					onConfirm={() => {
						setConfirmClose(false);
						(pendingExit.current ?? props.onClose)();
					}}
				>
					<p>Your changes have not been saved and will be lost.</p>
				</ConfirmDialog>
			) : null}
		</>
	);
}

// Overlays unmount instead of closing, so antd never restores focus.
// Capture it during render, before antd's focus lock moves it inside.
function useRestoreFocus() {
	const [previousFocus] = useState(() =>
		document.activeElement instanceof HTMLElement ? document.activeElement : null
	);
	useEffect(
		() => () => {
			const scrollX = window.scrollX;
			const scrollY = window.scrollY;
			previousFocus?.focus({ preventScroll: true });
			window.scrollTo(scrollX, scrollY);
		},
		[previousFocus]
	);
}

export function ConfirmDialog(props: {
	title: string;
	children?: ReactNode;
	confirmLabel?: ReactNode;
	cancelLabel?: ReactNode | null;
	destructive?: boolean;
	confirmDisabled?: boolean;
	onCancel: () => void;
	onConfirm: () => void;
}) {
	useRestoreFocus();
	return (
		<Modal
			open
			transitionName=""
			maskTransitionName=""
			// Above antd's deepest drawer stack (base 1000 + up to 1000), so a confirm is never hidden.
			zIndex={2100}
			width={420}
			centered
			closable={false}
			title={props.title}
			onCancel={props.onCancel}
			classNames={{
				container: 'confirm-dialog',
				header: 'confirm-dialog-header',
				body: 'confirm-dialog-body',
				footer: 'confirm-dialog-footer'
			}}
			footer={
				<>
					{props.cancelLabel === null ? null : (
						<Button onClick={props.onCancel}>{props.cancelLabel ?? 'Cancel'}</Button>
					)}
					<Button
						type={props.destructive ? 'default' : 'primary'}
						danger={props.destructive}
						disabled={props.confirmDisabled}
						onClick={props.onConfirm}
					>
						{props.confirmLabel ?? 'Confirm'}
					</Button>
				</>
			}
		>
			{props.children}
		</Modal>
	);
}

const bannerTypes = {
	ok: ['success', CheckCircle2],
	warn: ['warning', AlertTriangle],
	bad: ['error', XCircle],
	info: ['info', Info],
	loading: ['info', Loader2]
} as const;

export function StatusBanner(props: {
	state: 'ok' | 'warn' | 'bad' | 'loading' | 'info';
	title: string;
	children?: ReactNode;
	action?: ReactNode;
}) {
	const [type, Icon] = bannerTypes[props.state];
	return (
		<Alert
			className={`status-banner ${props.state}`}
			type={type}
			showIcon
			icon={<Icon size={18} className={props.state === 'loading' ? 'spin' : undefined} />}
			title={props.title}
			description={props.children}
			action={props.action}
		/>
	);
}

export function EmptyState(props: { title: string; description: string; action?: ReactNode }) {
	return (
		<Empty
			className="empty-state"
			image={false}
			styles={{ root: { margin: 0, lineHeight: 'normal' }, image: { display: 'none' } }}
			description={
				<>
					<h3>{props.title}</h3>
					<p>{props.description}</p>
				</>
			}
		>
			{props.action}
		</Empty>
	);
}

function FieldHelp({ id, text }: { id: string; text: string }) {
	return (
		<>
			<span hidden id={id}>
				{text}
			</span>
			<AntTooltip
				title={formatTooltipContent(text)}
				placement="right"
				arrow={false}
				trigger="hover"
				motion={{ motionName: '' }}
			>
				<span className="help-icon" aria-hidden="true">
					<HelpCircle size={13} />
				</span>
			</AntTooltip>
		</>
	);
}

export function Field(props: {
	label: string;
	children:
		| ReactElement<{ id?: string; 'aria-describedby'?: string; 'aria-invalid'?: boolean }>
		| ((id: string, hintId?: string, invalid?: boolean) => ReactNode);
	hint?: string;
	className?: string;
	tooltip?: string;
	// The dotted path this field edits within its drawer's value, such as
	// `jwks.url`: it is marked when the schema requires it, and shows schema
	// errors for it after a save attempt.
	path?: string;
	// Set on a field the form needs beyond the schema (e.g. a name identifying
	// the item): whether it is empty. It is marked as required, and saving
	// fails while it is empty.
	missing?: boolean;
}) {
	const generatedId = useId();
	const hintId = useId();
	const field = useFieldError<HTMLDivElement>(props.path, props.missing);
	const hint = field.error ?? props.hint;
	const helpId = useId();
	const describedBy =
		[hint && hintId, props.tooltip && helpId].filter(Boolean).join(' ') || undefined;
	const id =
		typeof props.children === 'function' ? generatedId : (props.children.props.id ?? generatedId);
	const className = ['field', props.className, field.error ? 'invalid' : null]
		.filter(Boolean)
		.join(' ');
	return (
		<div ref={field.ref} className={className}>
			<span className="field-label">
				<label htmlFor={id} className={field.required ? 'field-required' : undefined}>
					{props.label}
				</label>
				{props.tooltip ? <FieldHelp id={helpId} text={props.tooltip} /> : null}
			</span>
			{typeof props.children === 'function'
				? props.children(id, describedBy, Boolean(field.error))
				: cloneElement(props.children, {
						id,
						'aria-describedby':
							[props.children.props['aria-describedby'], describedBy].filter(Boolean).join(' ') ||
							undefined,
						'aria-invalid': field.error ? true : props.children.props['aria-invalid']
					})}
			{hint ? <small id={hintId}>{hint}</small> : null}
		</div>
	);
}

export function FieldGroup(props: {
	label: string;
	children: ReactNode;
	hint?: string;
	className?: string;
	tooltip?: string;
	// As for Field.
	path?: string;
	missing?: boolean;
}) {
	const field = useFieldError<HTMLFieldSetElement>(props.path, props.missing);
	const hint = field.error ?? props.hint;
	const helpId = useId();
	return (
		<fieldset
			ref={field.ref}
			aria-label={props.label}
			aria-describedby={props.tooltip ? helpId : undefined}
			className={['field', props.className, field.error ? 'invalid' : null]
				.filter(Boolean)
				.join(' ')}
		>
			<span className="field-label">
				{field.required ? <span className="field-required">{props.label}</span> : props.label}
				{props.tooltip ? <FieldHelp id={helpId} text={props.tooltip} /> : null}
			</span>
			{props.children}
			{hint ? <small>{hint}</small> : null}
		</fieldset>
	);
}

export function JsonBlock(props: { value: unknown }) {
	return <pre className="json-block">{JSON.stringify(props.value, null, 2)}</pre>;
}

export function YamlBlock(props: { value: unknown }) {
	const text = dump(props.value, { noRefs: true, lineWidth: 100 }).replace(/\n$/, '');
	return <YamlTextBlock value={text} />;
}

export function YamlTextBlock(props: { value: string; className?: string }) {
	const text = props.value.replace(/\n$/, '');
	const lines = text.split('\n');
	const keys = contentKeys(lines);
	return (
		<pre
			className={
				props.className ? `json-block yaml-block ${props.className}` : 'json-block yaml-block'
			}
		>
			{lines.map((line, index) => (
				<span className="yaml-line" key={keys[index]}>
					{highlightYamlLine(line)}
					{index < lines.length - 1 ? '\n' : null}
				</span>
			))}
		</pre>
	);
}

function highlightYamlLine(line: string) {
	const match = line.match(/^(\s*)([^:\n]+):(.*)$/);
	if (!match) return line;
	return (
		<>
			{match[1]}
			<span className="yaml-key">{match[2]}</span>
			<span className="yaml-punctuation">:</span>
			<span className="yaml-value">{match[3]}</span>
		</>
	);
}

export function formatNumber(value: number | null | undefined) {
	return typeof value === 'number' ? new Intl.NumberFormat().format(value) : 'n/a';
}

export function formatDate(value: string | null | undefined) {
	if (!value) return 'n/a';
	return new Intl.DateTimeFormat(undefined, {
		hour: '2-digit',
		minute: '2-digit',
		second: '2-digit',
		month: 'short',
		day: 'numeric'
	}).format(new Date(value));
}

export function formatRelativeTime(value: string | null | undefined) {
	if (!value) return 'n/a';
	const deltaMs = new Date(value).getTime() - Date.now();
	const abs = Math.abs(deltaMs);
	const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: 'auto' });
	if (abs < 60_000) return rtf.format(Math.round(deltaMs / 1_000), 'second');
	if (abs < 3_600_000) return rtf.format(Math.round(deltaMs / 60_000), 'minute');
	if (abs < 86_400_000) return rtf.format(Math.round(deltaMs / 3_600_000), 'hour');
	return rtf.format(Math.round(deltaMs / 86_400_000), 'day');
}
