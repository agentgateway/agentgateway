export const enCore = {
	common: {
		apply: 'Apply',
		auto: 'Auto',
		back: 'Back',
		cancel: 'Cancel',
		clear: 'Clear',
		close: 'Close',
		confirm: 'Confirm',
		copied: 'Copied',
		copy: 'Copy',
		create: 'Create',
		delete: 'Delete',
		discardChanges: 'Discard changes',
		edit: 'Edit',
		enabled: 'Enabled',
		disabled: 'Disabled',
		loading: 'Loading...',
		noMatches: 'No matches',
		noOptions: 'No options',
		noMatchesCustomValues: 'No matches. Custom values are allowed.',
		noValuesFound: 'No values found.',
		none: 'None',
		notAvailable: 'n/a',
		optional: 'Optional',
		refresh: 'Refresh',
		remove: 'Remove',
		required: 'Required',
		reset: 'Reset',
		save: 'Save',
		saveFailed: 'Save failed',
		saving: 'Saving...',
		search: 'Search {{label}}',
		searchPlaceholder: 'Search {{label}}...',
		select: 'Select',
		showOptions: 'Show {{label}} options',
		viewDiff: 'View diff'
	},
	language: {
		english: 'English',
		select: 'Select language',
		simplifiedChinese: '简体中文'
	},
	dateRange: {
		apply: 'Apply',
		cancel: 'Cancel',
		from: 'From',
		interval: 'Interval',
		intervalSummary: 'Interval: {{duration}} · {{timezone}}',
		invalidDate: 'Invalid date',
		last1Hour: 'Last 1 hour',
		last12Hours: 'Last 12 hours',
		last24Hours: 'Last 24 hours',
		last7Days: 'Last 7 days',
		last14Days: 'Last 14 days',
		last30Days: 'Last 30 days',
		now: 'Now',
		quickRanges: 'Quick ranges',
		timeRange: 'Time range',
		to: 'To',
		second_one: '{{count}} second',
		second_other: '{{count}} seconds',
		minute_one: '{{count}} minute',
		minute_other: '{{count}} minutes',
		hour_one: '{{count}} hour',
		hour_other: '{{count}} hours',
		day_one: '{{count}} day',
		day_other: '{{count}} days'
	},
	drawer: {
		back: 'Back',
		discardUnsavedChanges: 'Discard unsaved changes?',
		invalidConfiguration: 'Invalid configuration',
		raw: 'Raw',
		rawModeUnavailable: 'Raw mode is unavailable',
		rawModeUnavailableBody: 'Part of the form is not valid yet. Fix it to edit as raw YAML.',
		unsavedChangesMessage: 'Your changes have not been saved and will be lost.'
	},
	schema: {
		array: 'array',
		help: 'Help',
		object: 'object',
		oneOf: 'One of:',
		required: 'required',
		value: 'value'
	},
	shell: {
		accountLabel: 'Account: {{label}}',
		accountMenu: 'Your account',
		brandHome: 'agentgateway home',
		breadcrumb: 'Breadcrumb',
		clientSetup: 'Client Setup',
		configReloadFailed: 'Configuration reload failed',
		configReloadFailedBody:
			'The last configuration reload was rejected, so the gateway is still running the previous configuration. Fix the configuration and save it to retry.',
		documentation: 'Documentation',
		feedback: 'Feedback',
		gatewayOverview: 'Gateway overview',
		llmConfiguration: 'LLM configuration',
		loadingRawConfiguration: 'Loading raw configuration...',
		mcpConfiguration: 'MCP configuration',
		policyTools: 'Policy tools',
		primaryNavigation: 'Primary',
		projectLinks: 'Project links',
		readOnlyMode: 'Read-only mode',
		readOnlyModeBody: 'The UI is configured as read-only. Editing is disabled.',
		signedIn: 'Signed in',
		signedInAs: 'Signed in as',
		signOut: 'Sign out',
		toggleTheme: 'Toggle theme',
		trafficConfiguration: 'Traffic configuration'
	},
	nav: {
		analytics: 'Analytics',
		celPlayground: 'CEL Playground',
		chatPlayground: 'Chat Playground',
		clientSetup: 'Client Setup',
		costs: 'Costs',
		gateway: 'Gateway',
		gateways: 'Gateways',
		getStarted: 'Get started',
		guardrails: 'Guardrails',
		home: 'Home',
		keys: 'Virtual API Keys',
		listeners: 'Listeners',
		llm: 'LLM',
		logs: 'Logs',
		mcp: 'MCP',
		models: 'Models',
		observability: 'Observability',
		policies: 'Policies',
		providers: 'Providers',
		rawConfiguration: 'Raw Configuration',
		routes: 'Routes',
		servers: 'Servers',
		settings: 'Settings',
		toolPlayground: 'Tool Playground',
		tools: 'Tools',
		traffic: 'Traffic',
		ui: 'UI'
	},
	errors: {
		yamlRoundTripMismatch: 'edited YAML does not round-trip to the requested value',
		staleWriteConflict:
			'Configuration changed on the server while you were editing. Reload and review before saving again.'
	},
	components: {
		configDiff: {
			hybridFileWriteMessage:
				'File configuration is read-only in hybrid mode. Copy this diff and update the configuration file directly.',
			hybridFileWriteOverrideMessage:
				'Override active. Click to write this change to the configuration file.',
			noDiff: 'No diff'
		},
		copy: {
			copyFailed: 'Copy failed',
			copyKey: 'Copy key',
			copyToClipboard: 'Copy to clipboard'
		},
		gatewayBinding: {
			allListeners: '{{name}} (all listeners)',
			automatic: 'Automatic',
			automaticDescription: 'The default gateway when it serves HTTP, otherwise port {{port}}.',
			dedicatedPort: 'Dedicated port',
			dedicatedPortDescription: 'Bind this surface on its own listener port.',
			listenerCount_one: '{{count}} listener',
			listenerCount_other: '{{count}} listeners',
			port: 'Port',
			portNumber: 'Port {{port}}'
		},
		multiCheckbox: {
			noMatchingValues: 'No matching values.'
		},
		catalogModel: {
			loading: 'Loading model catalog...',
			noMatches: 'No catalog matches. Custom model names are allowed.',
			placeholder: 'Select or type a model'
		},
		wildcardModel: {
			placeholder: 'Model name'
		},
		modelOptions: {
			virtualModel: 'Virtual model'
		}
	},
	api: {
		authenticationRequired: 'Authentication required. Please sign in and reload the page.',
		couldNotReach: 'Could not reach {{url}}: {{message}}',
		logStreamFailed: 'log stream failed',
		mcpGatewayStatus: 'MCP gateway returned {{status}} {{statusText}} from {{url}}',
		requestFailed: 'request failed'
	},
	hooks: {
		configCouldNotBeRead: 'The gateway configuration could not be read.',
		hybridFileReadOnly:
			'File configuration is read-only in hybrid mode. Copy the diff and update the configuration file directly.',
		staleResourceWrite:
			'This resource changed after you opened it. Reopen it to load the latest version, then reapply your changes.',
		uiReadOnly: 'The UI is configured as read-only.'
	},
	validation: {
		configValidationFailed: 'Configuration validation failed: {{errors}}',
		invalidConfigValue: 'Invalid configuration value.',
		invalidValue: 'Invalid value',
		invalidValueLower: 'invalid value',
		invalidYaml: 'Invalid YAML',
		invalidYamlSentence: 'Invalid YAML.',
		unknownField: 'Unknown field',
		yamlMustBeObject: 'Configuration must be a YAML object.'
	},
	config: {
		customProvider: 'Custom',
		warnings: {
			azureResourceNameRecommended: 'Azure models should set a resource name.',
			bedrockRegionRecommended: 'Bedrock models should set an AWS region.',
			duplicateMcpServers: 'Duplicate MCP server names: {{names}}.',
			duplicateModelIds: 'Duplicate model IDs: {{ids}}.',
			duplicateModelNames:
				'Duplicate model names: {{names}}. List order breaks ties between matching entries that allow the request. Add a unique id to each entry in your configuration to clear this warning.',
			modelNameRequired: 'Model name is required.',
			modelWarningEntry: '{{model}}: {{warning}}',
			providerReferenceRequired: 'Provider reference is required.',
			providerRequired: 'Provider is required.',
			referencedModelUpstreamOnly: 'Referenced models can only set the upstream model.',
			unnamedModel: 'Unnamed model',
			vertexProjectRecommended: 'Vertex models should set a project.',
			virtualApiKeyMode:
				'Virtual API key mode is {{mode}}; unauthenticated requests may be accepted.'
		}
	},
	home: {
		configApiUnavailable: 'Configuration API unavailable',
		configureUiPolicies: 'Configure UI policies',
		counts: {
			bind_one: '{{count}} bind',
			bind_other: '{{count}} binds',
			configuredServer_one: '{{count}} configured server',
			configuredServer_other: '{{count}} configured servers',
			gateway_one: '{{count}} gateway',
			gateway_other: '{{count}} gateways',
			listener_one: '{{count}} listener',
			listener_other: '{{count}} listeners',
			model_one: '{{count}} model',
			model_other: '{{count}} models',
			route_one: '{{count}} route',
			route_other: '{{count}} routes',
			sharedProvider_one: '{{count}} shared provider',
			sharedProvider_other: '{{count}} shared providers',
			virtualModel_one: '{{count}} virtual model',
			virtualModel_other: '{{count}} virtual models'
		},
		docs: 'Docs',
		endpointGateway: 'Gateway {{gateways}}',
		gatewaySurfaces: 'Gateway surfaces',
		loadingConfig: 'Loading gateway configuration',
		startup: {
			continue: 'Continue',
			intro: 'Choose what this gateway will serve. Anything skipped can be enabled later.',
			llmDescription: 'Models, providers, and API keys.',
			mcpDescription: 'MCP servers and tools.',
			skipSetup: 'Skip setup',
			trafficDescription: 'HTTP and TCP routes and backends.',
			welcome: 'Welcome to Agentgateway'
		},
		surfaces: {
			llmEnable: 'Enable LLM',
			llmEnabled: 'LLM enabled',
			llmSetupLabel: 'Set up models',
			llmSetupText: 'Add a model before LLM traffic can be served.',
			mcpEnable: 'Enable MCP',
			mcpEnabled: 'MCP enabled',
			mcpSetupLabel: 'Set up servers',
			mcpSetupText: 'Add an MCP target before tools are available.',
			trafficEnable: 'Enable Traffic',
			trafficEnabled: 'Traffic enabled',
			trafficGatewaysSetupLabel: 'Set up gateways',
			trafficGatewaysSetupText: 'Add a gateway before HTTP traffic can be served.',
			trafficListenersSetupLabel: 'Set up listeners',
			trafficListenersSetupText: 'Add a listener before HTTP or TCP traffic can be served.'
		},
		title: 'Gateway Overview',
		uiExposedBody:
			'Unauthenticated users can access the UI; consider adding authentication or authorization policies to secure the UI.',
		uiExposedTitle: 'UI is exposed without authentication',
		warningCount_one: '{{count}} warning',
		warningCount_other: '{{count}} warnings'
	},
	getStarted: {
		advanced: 'Advanced',
		automaticGateway: 'Automatic ({{gateways}})',
		backToHome: 'Back to home',
		createDefaultGateway: 'Create a default gateway.',
		enable: 'Enable',
		llm: {
			continue: 'Continue to models',
			description: 'Add LLM settings to the configuration, then set up models.',
			title: 'Enable LLM'
		},
		mcp: {
			continue: 'Continue to servers',
			description: 'Add MCP settings to the configuration, then connect servers.',
			title: 'Enable MCP'
		},
		opening: 'Opening {{destination}}',
		traffic: {
			continue: 'Continue to gateways',
			description: 'Add traffic settings to the configuration, then set up gateways and routes.',
			title: 'Enable Traffic'
		},
		useConfiguredGateway: 'Use the configured gateway.'
	},
	login: {
		description: 'Sign in with your organization’s identity provider to continue.',
		heading: 'Sign in',
		pageTitle: 'Sign in · Agentgateway',
		signInWithSso: 'Sign in with SSO'
	},
	editorContracts: {
		unsupportedInForm: 'The form editor only supports {{supports}}, so this is edited as raw YAML.',
		lostFieldsTitle: 'This form cannot show all of this configuration',
		lostFieldsBody:
			'Saving will overwrite {{fields}}. Edit it as raw YAML (the code icon) to keep them.',
		lostFieldsParts: 'parts of it'
	}
} as const;
