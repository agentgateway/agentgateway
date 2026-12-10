export type SchemaLocaleBundle = {
	readonly overrides: Readonly<Record<string, string>>;
	readonly config: Readonly<Record<string, string>>;
	readonly cel: Readonly<Record<string, string>>;
};

const zhCNSchema: SchemaLocaleBundle = {
	overrides: {
		'/$defs/CorsSerde/properties/allowHeaders':
			'浏览器预检请求允许携带的请求头。调试期间可使用 `*`，生产环境建议收窄范围。',
		'/$defs/CorsSerde/properties/allowMethods':
			'浏览器预检请求允许的 HTTP 方法。调试台通常需要 `GET` 和 `POST`。',
		'/$defs/CorsSerde/properties/allowOrigins':
			'允许调用此监听器的浏览器来源，请填写精确来源（例如 `http://localhost:19000`）。',
		'/$defs/CorsSerde/properties/exposeHeaders':
			'允许浏览器 JavaScript 读取的响应头。MCP 调试台需要暴露 `Mcp-Session-Id`。',
		'/$defs/LocalJwtConfig/oneOf/1/properties/audiences':
			'允许的受众（`audience`）声明列表。仅当网关无需校验受众匹配时留空。',
		'/$defs/LocalJwtConfig/oneOf/1/properties/issuer': '所接受 JWT 预期的签发者（`issuer`）声明。',
		'/$defs/LocalJwtConfig/oneOf/1/properties/jwks':
			'用于校验 JWT 签名的 JWKS，支持内联 JSON、文件引用或远程 URL 对象。',
		'/$defs/LocalJwtConfig/oneOf/1/properties/mode':
			'`strict` 要求携带有效 JWT；`optional` 仅在携带 JWT 时校验；`permissive` 永远不拒绝请求。',
		'/$defs/RateLimitSpec/properties/fillInterval':
			'令牌桶补充令牌的时间间隔，例如 `1s`、`60s` 或 `1m`。',
		'/$defs/RateLimitSpec/properties/maxTokens': '本地令牌桶允许的最大突发容量。',
		'/$defs/RateLimitSpec/properties/tokensPerFill': '每个补充间隔向令牌桶中新增的令牌数。',
		'/$defs/RateLimitSpec/properties/type':
			'指定该限流规则按请求即时计数，还是在 LLM 响应完成后按 Token 计数。'
	},
	config: {
		'/$defs/APIKeyMode': 'API 密钥身份认证的校验模式。',
		'/$defs/APIKeyMode/oneOf/0': '要求提供有效的 API 密钥。',
		'/$defs/APIKeyMode/oneOf/1':
			'若请求携带 API 密钥，则对其进行校验。\n这是默认选项。\n警告：此模式允许未携带 API 密钥的请求通过。',
		'/$defs/APIKeyMode/oneOf/2':
			'解码有效的 API 密钥以供后续策略使用。\n警告：此模式允许缺少 API 密钥或密钥无效的请求通过。',
		'/$defs/AccessLogFields/properties/add': '通过 CEL 表达式计算并添加的访问日志字段。',
		'/$defs/AccessLogFields/properties/remove': '要移除的访问日志字段名称。',
		'/$defs/AccessLogPreset/oneOf/0':
			'为标准输出（stdout）访问日志使用与 OTel 对齐的内置 HTTP 字段集。',
		'/$defs/Action/oneOf/0': '将匹配的内容替换为脱敏后的文本。',
		'/$defs/Action/oneOf/1': '当内容匹配时拒绝请求或响应。',
		'/$defs/Action/oneOf/2':
			'观察模式：记录护栏本应执行的操作（指标与结构化日志），但绝不拦截或脱敏——内容始终原样放行。',
		'/$defs/ActorTokenSpec/properties/enforceMayAct':
			'在执行令牌交换前，强制校验主体令牌的 `may_act` 声明已授权该委托方。',
		'/$defs/ActorTokenSpec/properties/source':
			'从传入请求中读取委托方令牌的位置。允许使用 CEL `expression` 源（仅限提取）。与主体令牌不同，委托方令牌没有默认读取位置。',
		'/$defs/ActorTokenSpec/properties/tokenType':
			'RFC 8693 委托方令牌类型 URN；省略时默认为 access_token 且仍会随请求发送',
		'/$defs/AnalyzeTextConfig': 'Analyze Text API 配置。',
		'/$defs/AnalyzeTextConfig/properties/apiVersion': '要使用的 API 版本（默认："2024-09-01"）',
		'/$defs/AnalyzeTextConfig/properties/blocklistNames': '需要检查的阻止列表名称',
		'/$defs/AnalyzeTextConfig/properties/categoryThresholds':
			'按类别设置的严重性阈值；未列出的类别不会被拦截。与 `severityThreshold` 互斥。',
		'/$defs/AnalyzeTextConfig/properties/haltOnBlocklistHit':
			'设为 true 时，一旦命中阻止列表即停止后续分析',
		'/$defs/AnalyzeTextConfig/properties/severityThreshold':
			'严重性阈值（FourSeverityLevels 下为 0–6）。达到或超过该级别的内容将被拦截。默认值：2。',
		'/$defs/AnthropicProvider/properties/model':
			'发送给 Anthropic 的模型 ID，将覆盖客户端请求中的模型。',
		'/$defs/AuthorizationLocation/oneOf/0': '从 HTTP 请求头读取凭据。',
		'/$defs/AuthorizationLocation/oneOf/0/properties/header/properties/name':
			'包含凭据的请求头名称。',
		'/$defs/AuthorizationLocation/oneOf/0/properties/header/properties/prefix':
			'校验前要从请求头值中移除的前缀，例如 `Bearer ` 或 `Basic `。',
		'/$defs/AuthorizationLocation/oneOf/1': '从 URL 查询参数读取凭据。',
		'/$defs/AuthorizationLocation/oneOf/1/properties/queryParameter/properties/name':
			'包含凭据的查询参数名称。',
		'/$defs/AuthorizationLocation/oneOf/2': '从请求 Cookie 中读取凭据。',
		'/$defs/AuthorizationLocation/oneOf/2/properties/cookie/properties/name':
			'包含凭据的 Cookie 名称。',
		'/$defs/AuthorizationLocation/oneOf/3':
			'通过针对传入请求求值的 CEL 表达式读取凭据。\n该 CEL 表达式需返回凭据字符串。此位置仅支持提取凭据，不支持插入凭据。',
		'/$defs/AwsAssumeRole/properties/externalId':
			'当角色的信任策略要求提供 `sts:ExternalId` 时设置。长度为 2 至 1224 个字符，需匹配 `[\\w+=,.@:/-]`。',
		'/$defs/AwsAssumeRole/properties/roleArn': '要代入的 AWS IAM 角色 ARN。',
		'/$defs/AwsAssumeRole/properties/sessionName':
			'用于 CloudTrail 及成本与使用情况报告（CUR）归因的自定义会话名称（RoleSessionName）。可配置为静态字符串，或通过 `{expression: ...}` 指定针对每个请求求值的 CEL 表达式。最长 64 个字符，需匹配 `[\\w+=,.@-]`。未设置时由 AWS SDK 自动生成随机会话名称。',
		'/$defs/AwsAssumeRole/properties/tags':
			'传递给 STS AssumeRole 的会话标签，用于成本归因。激活为成本分配标签后，各标签将显示在 AWS 成本与使用情况报告的 `resourceTags/user:TagKey` 下。标签值可为静态值（`value`）或针对每个请求求值的 CEL 表达式（`expression`）。',
		'/$defs/AwsAuth/anyOf/0': '使用显式 AWS 凭据',
		'/$defs/AwsAuth/anyOf/0/properties/serviceName':
			'AWS SigV4 签名服务名称（例如 "bedrock"、"bedrock-agentcore" 或 "execute-api"）。',
		'/$defs/AwsAuth/anyOf/1': '使用隐式 AWS 身份认证（环境变量、IAM 角色等）',
		'/$defs/AwsAuth/anyOf/1/properties/assumeRole': '对请求签名之前可选代入的 AWS STS 角色。',
		'/$defs/AwsAuth/anyOf/1/properties/region':
			'AWS SigV4 签名区域（例如 "us-east-1"）。未设置时，类型化 AWS 后端可能会自动提供该区域；否则使用运行环境中的 AWS 区域。',
		'/$defs/AwsAuth/anyOf/1/properties/serviceName':
			'AWS SigV4 签名服务名称（例如 "bedrock"、"bedrock-agentcore" 或 "execute-api"）。',
		'/$defs/AwsSessionName':
			'配置形式的会话名称（RoleSessionName）：可为静态字符串，或针对每个请求求值的 CEL 表达式。采用无标签形式，因此普通字符串仍保留其原有含义。',
		'/$defs/AwsSessionName/anyOf/0': '静态会话名称。',
		'/$defs/AwsSessionName/anyOf/1':
			'针对每个请求求值以生成会话名称的 CEL 表达式，例如 `jwt.sub` 或 `request.headers["x-team"]`。若表达式在请求处理时无法生成有效的会话名称，该请求将被拒绝。',
		'/$defs/AwsSessionTag':
			'传递给 AWS STS AssumeRole 用于成本归因的会话标签。\n`value` 和 `expression` 必须且只能设置其中一项。',
		'/$defs/AwsSessionTag/properties/expression':
			'针对每个请求求值的 CEL 表达式，用于生成标签值，例如 `jwt.sub` 或 `request.headers["x-app"]`。若表达式在请求时未能生成有效的标签值，则拒绝该请求。',
		'/$defs/AwsSessionTag/properties/key': '标签键。',
		'/$defs/AwsSessionTag/properties/value': '静态标签值。',
		'/$defs/AzureAuth/oneOf/0': '使用显式 Azure 凭据',
		'/$defs/AzureAuth/oneOf/1': '使用隐式 Azure 身份认证。请注意，此方式仅适用于开发调试场景！',
		'/$defs/AzureAuth/oneOf/2':
			'根据运行环境自动检测身份认证方式。在 K8s 上使用工作负载身份，在 Azure VM 上使用托管身份，在本地则使用开发者工具。',
		'/$defs/AzureAuth/properties/scopes':
			'为 Azure 访问令牌请求的作用域。未设置时，将根据后端主机名自动推断作用域。',
		'/$defs/AzureContentSafety':
			'Azure Content Safety 集成配置。\n\n通过 Azure AI Content Safety API 检测有害内容与越狱尝试。所有已启用的检测功能共用同一端点和身份认证配置。',
		'/$defs/AzureContentSafety/properties/action':
			'决定是拒绝被标记的内容，还是仅进行观察。默认为 `reject`（强制执行）。',
		'/$defs/AzureContentSafety/properties/analyzeText':
			'文本分析（Analyze Text）配置，用于检测有害内容类别（仇恨 Hate、自残 SelfHarm、色情 Sexual、暴力 Violence）以及阻止列表命中情况。',
		'/$defs/AzureContentSafety/properties/detectJailbreak':
			'文本越狱检测（Detect Text Jailbreak）配置，用于检测越狱尝试。仅适用于请求护栏。',
		'/$defs/AzureContentSafety/properties/endpoint':
			'Azure Content Safety 端点主机名（例如 "<resource-name>.cognitiveservices.azure.com"）',
		'/$defs/AzureContentSafety/properties/failureMode':
			'当提供商不可达或返回错误时的行为。默认为 `failClosed`。',
		'/$defs/AzureContentSafety/properties/policies':
			'用于 Azure 身份认证的后端策略（可选，默认使用隐式 Azure 身份认证）。未指定位置时，密钥认证默认使用 `Ocp-Apim-Subscription-Key` 请求头。',
		'/$defs/AzureProvider/properties/apiVersion': '端点使用的 Azure API 版本查询参数。',
		'/$defs/AzureProvider/properties/model': '发送给 Azure 的模型 ID，将覆盖客户端请求中的模型。',
		'/$defs/AzureProvider/properties/projectName':
			'用于项目级 OpenAI 兼容 API 的 Foundry 项目名称，用于构造 `/api/projects/{projectName}/openai/v1/...` 形式的路径。此字段与用于构造主机的 `resourceName` 不同。',
		'/$defs/AzureProvider/properties/resourceName': '用于构造端点主机的 Azure 资源名称。',
		'/$defs/AzureProvider/properties/resourceType': 'Azure 端点类型，决定主机名后缀。',
		'/$defs/AzureResourceType': '要连接的 Azure 端点类型。',
		'/$defs/AzureResourceType/oneOf/0': 'Azure OpenAI 服务端点：`{resourceName}.openai.azure.com`',
		'/$defs/AzureResourceType/oneOf/1':
			'Azure AI Foundry：项目级端点位于 `{resourceName}.services.ai.azure.com`，资源级 SystemOne 端点位于 `{resourceName}.cognitiveservices.azure.com`。使用 `project_name` 构造 `/api/projects/{project}/openai/v1/...` 等路径。',
		'/$defs/AzureResourceType/oneOf/2':
			'Azure AI Foundry：项目级端点位于 `{resourceName}.services.ai.azure.com`，资源级 SystemOne 端点位于 `{resourceName}.cognitiveservices.azure.com`。使用 `project_name` 构造 `/api/projects/{project}/openai/v1/...` 等路径。',
		'/$defs/BackendAuth/oneOf/0': '将经过校验的传入 JWT 转发至后端。',
		'/$defs/BackendAuth/oneOf/0/properties/passthrough/properties/location':
			'转发凭据在后端请求中的放置位置。',
		'/$defs/BackendAuth/oneOf/1':
			'向后端发送配置的机密值，或根据请求计算生成的值。\n`value` 和 `expression` 必须且只能设置其中一项。',
		'/$defs/BackendAuth/oneOf/1/properties/key/properties/expression':
			'针对请求求值以生成待发送值的 CEL 表达式。\n若求值失败或未返回字符串，则会改为清空目标位置。',
		'/$defs/BackendAuth/oneOf/1/properties/key/properties/location':
			'机密值在后端请求中的放置位置。',
		'/$defs/BackendAuth/oneOf/1/properties/key/properties/value':
			'要发送至后端的机密值。支持监听文件引用变更，轮换文件后无需重启即可自动重新加载。',
		'/$defs/BackendAuth/oneOf/2': '向 Google Cloud 服务进行身份认证。',
		'/$defs/BackendAuth/oneOf/3': '使用 AWS 凭据为后端请求签名。',
		'/$defs/BackendAuth/oneOf/4': '向 Azure 服务进行身份认证。',
		'/$defs/BackendAuth/oneOf/5': '向 GitHub Copilot 进行身份认证。',
		'/$defs/BackendAuth/oneOf/6': '使用私钥为每个请求签发短期 JWT。',
		'/$defs/BackendAuth/oneOf/7': '使用 OAuth 令牌交换流程获取后端访问令牌。',
		'/$defs/BackendAuth/oneOf/8': '使用 Cross App Access（身份断言 / ID-JAG）获取后端访问令牌。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/0': '将经过校验的传入 JWT 转发至后端。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/0/properties/passthrough/properties/location':
			'转发凭据在后端请求中的放置位置。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/1':
			'向后端发送配置的机密值，或根据请求计算生成的值。\n`value` 和 `expression` 必须且只能设置其中一项。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/1/properties/key/properties/expression':
			'针对请求求值以生成待发送值的 CEL 表达式。\n若求值失败或未返回字符串，则会改为清空目标位置。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/1/properties/key/properties/location':
			'机密值在后端请求中的放置位置。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/1/properties/key/properties/value':
			'要发送至后端的机密值。支持监听文件引用变更，轮换文件后无需重启即可自动重新加载。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/2': '向 Google Cloud 服务进行身份认证。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/3': '使用 AWS 凭据为后端请求签名。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/4': '向 Azure 服务进行身份认证。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/5': '向 GitHub Copilot 进行身份认证。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/6': '使用私钥为每个请求签发短期 JWT。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/7': '使用 OAuth 令牌交换流程获取后端访问令牌。',
		'/$defs/BackendAuthCompat/anyOf/1/oneOf/8':
			'使用 Cross App Access（身份断言 / ID-JAG）获取后端访问令牌。',
		'/$defs/BackendAuthCredential': '要注入后端请求的附加凭据。',
		'/$defs/BackendAuthCredential/properties/expression':
			'针对请求求值以生成凭据值的 CEL 表达式。\n若求值失败或未返回字符串，则会改为清空该凭据位置。',
		'/$defs/BackendAuthCredential/properties/gcp': '获取 Google Cloud 访问令牌或 ID 令牌。',
		'/$defs/BackendAuthCredential/properties/key':
			'凭据值。`key`、`expression` 和 `gcp` 必须且只能设置其中一项。',
		'/$defs/BackendAuthCredential/properties/location': '凭据在后端请求中的插入位置。',
		'/$defs/BackendConfig/properties/allowDynamicLoopback':
			'允许动态后端连接回环地址与链路本地地址（如云元数据服务器）。默认禁用，因为开启后请求将可访问网关所在主机的本地服务。',
		'/$defs/BackendConfig/properties/connectTimeout':
			'建立上游连接时的最长等待时间。默认为 11 秒。',
		'/$defs/BackendConfig/properties/h2KeepaliveInterval':
			'向上游连接发送 HTTP/2 PING 帧以进行存活探测的时间间隔。\n即使连接处于空闲状态也会发送 PING 帧，以便主动从连接池中驱逐失效连接。\n默认禁用（"0s"）。注意：许多 gRPC 服务器强制要求最小 PING 间隔，发送过于频繁的连接可能会被拒绝。',
		'/$defs/BackendConfig/properties/h2KeepaliveTimeout':
			'等待 PING ACK 响应的超时时间，超时后将判定连接失效并将其关闭。\n仅在设置了 h2_keepalive_interval 时生效。默认为 5s。',
		'/$defs/BackendConfig/properties/keepalives': '上游连接的 TCP 保活配置。',
		'/$defs/BackendConfig/properties/poolIdleTimeout': '空闲连接保持存活的最长持续时间。',
		'/$defs/BackendConfig/properties/poolMaxSize':
			'每个主机名在连接池中允许保留的最大连接数。设置后，将限制与任一主机保持存活的连接总数。\n注意：超出限制的并发连接仍会被创建，只是在使用后不会保留为空闲连接。\n未设置时不做限制。',
		'/$defs/BasicAuthMode': 'Basic Auth 的校验模式。',
		'/$defs/BasicAuthMode/oneOf/0': '要求提供有效的用户名和密码。',
		'/$defs/BasicAuthMode/oneOf/1':
			'若请求携带凭据，则对其进行校验。\n这是默认选项。\n警告：此模式允许未携带 Basic Auth 凭据的请求通过。',
		'/$defs/BedrockEndpointPreference/oneOf/0':
			'优先使用 Runtime；仅当模型目录标明该模型仅在 Mantle 上可用时使用 Mantle。',
		'/$defs/BedrockEndpointPreference/oneOf/1':
			'优先使用 Mantle；仅当模型目录标明该模型仅在 Runtime 上可用时使用 Runtime。',
		'/$defs/BedrockEndpointPreference/oneOf/2': '对话请求始终使用 Mantle；不支持的模型将请求失败。',
		'/$defs/BedrockEndpointPreference/oneOf/3':
			'对话请求始终使用 Runtime；不支持的模型将请求失败。',
		'/$defs/BedrockGuardrails': 'AWS Bedrock Guardrails 集成配置。',
		'/$defs/BedrockGuardrails/properties/action':
			'决定是执行护栏的判定结果，还是仅进行观察。\n\n`reject`（默认）会强制执行护栏判定：`BLOCKED` 评估结果将拒绝请求或响应，`ANONYMIZED` 评估结果会对匹配内容进行脱敏，与原有行为完全一致。\n\n`audit` 仅记录成功的评估结果而不执行其判定。即使 AWS 资源配置为 `BLOCK`/`ANONYMIZE`，`audit` 也保证网关侧不执行拦截或脱敏。',
		'/$defs/BedrockGuardrails/properties/failureMode':
			'当提供商不可达或返回错误时的行为。默认为 `failClosed`。',
		'/$defs/BedrockGuardrails/properties/guardrailIdentifier': '护栏的唯一标识符',
		'/$defs/BedrockGuardrails/properties/guardrailVersion': '护栏的版本',
		'/$defs/BedrockGuardrails/properties/policies':
			'用于 AWS 身份认证的后端策略（可选，默认使用隐式 AWS 身份认证）',
		'/$defs/BedrockGuardrails/properties/region': '部署该护栏的 AWS 区域',
		'/$defs/BedrockProvider/properties/endpointPreference':
			'优先使用的端点类型（Runtime 或 Mantle）。',
		'/$defs/BedrockProvider/properties/guardrailIdentifier': '要应用的 Bedrock 护栏标识符。',
		'/$defs/BedrockProvider/properties/guardrailVersion': '要应用的 Bedrock 护栏版本。',
		'/$defs/BedrockProvider/properties/model':
			'发送给 Bedrock 的模型 ID，将覆盖客户端请求中的模型。',
		'/$defs/BedrockProvider/properties/region': 'Bedrock 端点所在的 AWS 区域。',
		'/$defs/BindMode/oneOf/0': '在绑定地址上打开监听器套接字（常规行为）。',
		'/$defs/BindMode/oneOf/1':
			'不打开套接字。此绑定仅注册用于路由，仅可通过进程内重入访问（例如由其他监听器将 CONNECT 流量重定向至此绑定）。',
		'/$defs/BodyOptions/properties/allowPartialMessage':
			'当请求体超过 `maxRequestBytes` 时，是否发送截断后的部分请求体。',
		'/$defs/BodyOptions/properties/maxRequestBytes':
			'发送给授权服务的请求体最大字节数。默认为 8192 字节。',
		'/$defs/BodyOptions/properties/packAsBytes':
			'在 gRPC 授权检查中，是否将请求体作为原始字节发送。',
		'/$defs/BodySendMode/oneOf/0': '不将正文发送给外部处理服务。',
		'/$defs/BodySendMode/oneOf/1': '缓冲完整正文后发送给外部处理服务。',
		'/$defs/BodySendMode/oneOf/2': '在配置的上限内缓冲正文并发送给外部处理服务。',
		'/$defs/BodySendMode/oneOf/3': '与外部处理服务双向流式传输正文。',
		'/$defs/Budget':
			'附加到独立 API 密钥的命名预算。\n\n当提供商上报配置单位所需的 Token 用量或费用时，将在 LLM 响应完成后按实际用量扣费。无法获取用量的请求会被记录日志，但无法事后补扣或追溯拦截。',
		'/$defs/Budget/properties/limit': '该窗口内允许的最大用量。',
		'/$defs/Budget/properties/name': '此预算在所属 API 密钥内的稳定名称。',
		'/$defs/Budget/properties/onBudgetExceeded': '超出预算时采取的操作。',
		'/$defs/Budget/properties/window':
			'用于累计用量的滚动窗口。若未设置，用量将在该预算的整个生命周期内持续累计且永不重置。',
		'/$defs/BudgetTokens/properties/max': '最大推理 Token 预算。',
		'/$defs/BudgetTokens/properties/min': '最小推理 Token 预算。',
		'/$defs/BudgetWindow/properties/rolling':
			'固定用量窗口的时长，例如 `1h`、`24h` 或 `30d`。\n窗口按 Unix 纪元对齐，而非从首个请求开始计算：`1h` 按 UTC 整点对齐，`24h` 从 UTC 午夜开始，`30d` 按连续的 30 天周期划分，而非自然月。',
		'/$defs/Buffer/properties/request': '在转发前缓冲传入的请求体。',
		'/$defs/Buffer/properties/response': '在发送给客户端前缓冲上游响应体。',
		'/$defs/BufferBody/properties/failureMode':
			'当正文超过 maxBytes 时的行为：failClosed（拒绝）或 failOpen（继续放行）。',
		'/$defs/BufferBody/properties/maxBytes': '允许缓冲的最大正文大小（字节）。',
		'/$defs/Builtin/oneOf/0': '美国社会安全号码（SSN）模式。',
		'/$defs/Builtin/oneOf/1': '信用卡号模式。',
		'/$defs/Builtin/oneOf/2': '电话号码模式。',
		'/$defs/Builtin/oneOf/3': '电子邮箱地址模式。',
		'/$defs/Builtin/oneOf/4': '加拿大社会保险号码（SIN）模式。',
		'/$defs/CacheConfig/properties/key':
			'组成缓存键的 CEL 表达式。允许空键，但空键不会产生缓存命中。',
		'/$defs/CacheConfig/properties/maxEntries': '缓存中最多保留的结果条数。',
		'/$defs/CacheConfig/properties/ttl':
			'用于指定缓存结果复用时长的 CEL 表达式。返回值必须是时长或时间戳。',
		'/$defs/CalloutConfig/properties/tunnel':
			'用于转发网关外呼请求的 HTTP 代理隧道。未设置时，将使用 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY` 和 `NO_PROXY` 环境变量。\n对于自带隧道策略的后端、Kubernetes 服务，以及回环或链路本地地址（如云元数据服务器），外呼请求会直连发送。',
		'/$defs/CalloutLocalBackendPolicies':
			'支持重试的 HTTP 外部调用后端策略：包含基础后端策略以及 `retry`。',
		'/$defs/CalloutLocalBackendPolicies/properties/backendAuth': '发送至此后端的身份认证凭据。',
		'/$defs/CalloutLocalBackendPolicies/properties/backendTLS': '连接此后端时使用的 TLS 设置。',
		'/$defs/CalloutLocalBackendPolicies/properties/backendTunnel': '连接此后端时使用的隧道设置。',
		'/$defs/CalloutLocalBackendPolicies/properties/http': '此后端的 HTTP 协议设置。',
		'/$defs/CalloutLocalBackendPolicies/properties/requestHeaderModifier':
			'转发至此后端前修改请求头。',
		'/$defs/CalloutLocalBackendPolicies/properties/retry':
			'重试该外部调用。每次尝试均有独立的请求超时时间，因此持续超时的调用总耗时可能达到 `(attempts + 1) × timeout` 再加上退避时间。由于每次路由重试都会重新执行外部调用，此处重试次数会与路由重试次数相乘。',
		'/$defs/CalloutLocalBackendPolicies/properties/tcp': '此后端的 TCP 协议设置。',
		'/$defs/CalloutLocalBackendPolicies/properties/transformations': '修改此后端的请求与响应数据。',
		'/$defs/CalloutTunnel/properties/noProxy':
			'绕过代理直连的目标列表，遵循 `NO_PROXY` 语法：支持主机名（同时匹配子域名）、IP 地址、CIDR 或 `*`。',
		'/$defs/CalloutTunnel/properties/url': '代理服务器 URL，例如 `http://proxy.example.com:3128`。',
		'/$defs/Capabilities/properties/reasoning': '模型是否支持推理。',
		'/$defs/Capabilities/properties/structuredOutput': '模型是否支持 JSON Schema 结构化输出。',
		'/$defs/Capabilities/properties/temperature': '模型是否接受 temperature 参数。',
		'/$defs/Capabilities/properties/toolCall': '模型是否支持工具调用。',
		'/$defs/Catalog/properties/metadata': '标识自动生成的基础目录及其内容的最后变更时间。',
		'/$defs/Catalog/properties/providers': '提供商名称到其支持模型及定价的映射。',
		'/$defs/CatalogMetadata/properties/generatedAt': '生成目录内容最后一次变更的时间。',
		'/$defs/CatalogMetadata/properties/source': '为兼容旧版生成目录而保留的传统来源标识字段。',
		'/$defs/CategoryThresholds':
			'按类别设置的严重性阈值。仅检查列出的类别，未列出的类别不会被拦截。与 `severityThreshold` 互斥。',
		'/$defs/CategoryThresholds/properties/hate':
			'仇恨（Hate）类别阈值。达到或超过该级别的内容将被拦截。',
		'/$defs/CategoryThresholds/properties/selfHarm':
			'自残（SelfHarm）类别阈值。达到或超过该级别的内容将被拦截。',
		'/$defs/CategoryThresholds/properties/sexual':
			'色情（Sexual）类别阈值。达到或超过该级别的内容将被拦截。',
		'/$defs/CategoryThresholds/properties/violence':
			'暴力（Violence）类别阈值。达到或超过该级别的内容将被拦截。',
		'/$defs/CertificateHeader/oneOf/0': '在 `x5c` 字段中发送 X.509 证书链。',
		'/$defs/CertificateHeader/oneOf/1': '在 `x5t#S256` 字段中发送叶证书的 SHA-256 指纹。',
		'/$defs/Compression/properties/request': '应用于来自客户端请求的压缩配置。',
		'/$defs/Compression/properties/response': '对返回给客户端的响应应用的压缩配置。',
		'/$defs/CompressionAlgorithm': '压缩策略支持的 HTTP 内容编码格式。',
		'/$defs/CompressionRequest/properties/decompress':
			'在完成授权之后、执行路由级请求体感知策略及转发请求之前解压请求体。网关阶段策略看到的仍是编码后的请求体。',
		'/$defs/CompressionResponse/properties/compress':
			'压缩发送给客户端的响应体。仅对已知长度且不少于 32 字节的文本类型内容进行压缩，因此流式响应会按原样发送。已编码、部分响应（`Content-Range`）或标记为 `no-transform` 的响应不会被压缩。',
		'/$defs/ConcurrencyLimit': '限制单个键同时处于处理中的并发请求数。',
		'/$defs/ConcurrencyLimit/properties/key':
			'用于选择计数器的 CEL 表达式，例如 `jwt.sub` 或 `jwt.sub + "/" + llm.requestModel`。每个不同的值对应独立的计数器；未携带键、键为空或键无法求值的请求共用同一个计数器。',
		'/$defs/ConcurrencyLimit/properties/limit':
			'每个键允许的最大并发在途请求数。超出限制的请求将被拒绝并返回 429 状态码。',
		'/$defs/ConfigStoreMode/oneOf/0': '将所有由 UI 管理的配置存储在本地配置文件中。',
		'/$defs/ConfigStoreMode/oneOf/1':
			'以本地文件作为基线，并将由 UI 管理的覆盖层资源存储至已配置的数据库中。',
		'/$defs/ConfigStoreMode/oneOf/2': '禁止通过 UI 对配置执行写入操作。',
		'/$defs/Connect/properties/mode': '下游 HTTP CONNECT 请求的处理方式。',
		'/$defs/ConnectMode/oneOf/0': '拒绝 HTTP CONNECT 请求。',
		'/$defs/ConnectMode/oneOf/1': '按常规路由匹配流程路由 HTTP CONNECT 请求。',
		'/$defs/ConnectMode/oneOf/2': '将 HTTP CONNECT 请求作为隧道处理。',
		'/$defs/ContentScope':
			'提示词护栏要检查的请求或响应内容类别。加密载荷不在检查范围内；带签名的响应载荷会被扫描，但若脱敏操作会修改其内容，则会改为直接拒绝该响应。',
		'/$defs/ContentScope/oneOf/0': '系统/开发者提示词。',
		'/$defs/ContentScope/oneOf/1': '普通用户/助手消息文本以及明文推理内容块。',
		'/$defs/ContentScope/oneOf/2': '工具调用结果。',
		'/$defs/ContentScope/oneOf/3':
			'工具调用参数。\n\n在 Completions 等将工具参数作为不透明 JSON 发送的 API 中，参数会作为单个字符串整体脱敏，因此提示词护栏可能会将参数改写为无效 JSON。',
		'/$defs/CopilotProvider/properties/model':
			'发送给 GitHub Copilot 的模型 ID，将覆盖客户端请求中的模型。',
		'/$defs/CorsSerde/properties/allowCredentials':
			'在允许的 CORS 响应中添加 `Access-Control-Allow-Credentials: true`。',
		'/$defs/CorsSerde/properties/allowHeaders':
			'针对允许的预检请求，在 `Access-Control-Allow-Headers` 中返回的值。',
		'/$defs/CorsSerde/properties/allowMethods':
			'针对允许的预检请求，在 `Access-Control-Allow-Methods` 中返回的值。',
		'/$defs/CorsSerde/properties/allowOrigins':
			'可接收 CORS 响应头的请求来源。使用 `*` 可匹配任意来源。',
		'/$defs/CorsSerde/properties/exposeHeaders':
			'针对允许的 CORS 响应，在 `Access-Control-Expose-Headers` 中返回的值。',
		'/$defs/CorsSerde/properties/maxAge':
			'针对允许的预检请求，在 `Access-Control-Max-Age` 中返回的值。',
		'/$defs/CredentialProvider': '按凭据 URI 主机标识（authority）选择的内联凭据提供商后端。',
		'/$defs/CredentialProvider/properties/cacheTtl':
			'已获取凭据的复用时长。默认为 5 分钟；设为 `0s` 可禁用缓存。',
		'/$defs/CredentialProvider/properties/target': '用于解析凭据的后端及连接该后端时使用的策略。',
		'/$defs/CredentialProvider/properties/uriAuthority':
			'此提供商所处理的精确凭据 URI 主机标识（authority），例如 `kubernetes.io`。',
		'/$defs/CrossAppAccessAuth/properties/accessTokenScopes':
			'将 ID-JAG 交换为访问令牌时请求的 `scope` 值。未设置时继承 `scopes`；为空列表时省略 `scope`。',
		'/$defs/CrossAppAccessAuth/properties/audience':
			'资源授权服务器的标识符。签发的 ID-JAG 将绑定到此受众。',
		'/$defs/CrossAppAccessAuth/properties/cache':
			'响应缓存配置。默认使用最多 8192 条的内存缓存；当令牌端点未返回 `expires_in` 时，TTL 默认为 300s。将 `maxEntries` 设为 0 可禁用缓存。',
		'/$defs/CrossAppAccessAuth/properties/identityProvider':
			'用户的 IdP 授权服务器，用于执行 RFC 8693 令牌交换。',
		'/$defs/CrossAppAccessAuth/properties/resourceAuthorizationServer':
			'资源授权服务器，用于将 ID-JAG 交换为访问令牌。',
		'/$defs/CrossAppAccessAuth/properties/resources': '用于指定受保护资源 API 的 `resource` 参数。',
		'/$defs/CrossAppAccessAuth/properties/scopes':
			'从身份提供商获取 ID-JAG 时请求的 `scope` 值，以空格分隔发送。',
		'/$defs/CrossAppAccessAuth/properties/subjectToken':
			'发送给身份提供商的主体令牌。默认为从 Authorization Bearer 请求头读取的 OpenID Connect ID 令牌。',
		'/$defs/CrossAppAccessEndpoint':
			'后端引用，其 `host` URL 可包含请求路径，例如 `https://example.com/v1/route`。',
		'/$defs/CrossAppAccessEndpoint/oneOf/0':
			'服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/CrossAppAccessEndpoint/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/CrossAppAccessEndpoint/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/CrossAppAccessEndpoint/oneOf/1': '主机名或 IP 地址',
		'/$defs/CrossAppAccessEndpoint/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/CrossAppAccessEndpoint/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/CrossAppAccessEndpoint/properties/clientAuth':
			'调用令牌端点时使用的客户端身份认证方式。',
		'/$defs/CrossAppAccessEndpoint/properties/path': '后端上的令牌端点路径，默认为 "/"。',
		'/$defs/CrossAppAccessEndpoint/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/CrossAppAccessSubjectToken/properties/source':
			'主体令牌的读取位置。默认从 Authorization Bearer 请求头读取。',
		'/$defs/CrossAppAccessSubjectToken/properties/tokenType':
			'RFC 8693 主体令牌类型 URI。默认为 OpenID Connect ID 令牌。',
		'/$defs/Csrf/properties/additionalOrigins': '允许发送状态变更请求的额外受信任源。',
		'/$defs/CustomProvider/properties/formats': '此提供商支持的 API 负载格式及可选的路径覆盖配置。',
		'/$defs/CustomProvider/properties/model': '发送给提供商的模型 ID，将覆盖客户端请求中的模型。',
		'/$defs/CustomProvider/properties/providerOverride':
			'用于费用目录查找和遥测上报的提供商标识。内置命名提供商（如 cohere、mistral 等）会设置此项，以确保按正确的目录键解析费用；纯自定义提供商也可设置该项以匹配目录条目。未设置时回退为 "custom"。',
		'/$defs/DatabaseConfig': '数据库连接设置。',
		'/$defs/DatabaseConfig/properties/maxConnections':
			'此数据库连接池允许打开的最大连接数，默认为 5。\n当请求日志存储与配置存储的数据库设置相同时，两者共享同一个连接池并受此上限约束。',
		'/$defs/DatabaseConfig/properties/url':
			'数据库连接 URL。以 postgres:// 或 postgresql:// 开头的 URL 将使用 Postgres；其他值均视为 SQLite 数据库。',
		'/$defs/DatabaseLlmMode/oneOf/0': '仅存储 LLM 元数据，不存储提示词或输出内容。',
		'/$defs/DatabaseLlmMode/oneOf/1': '同时存储 LLM 元数据以及提示词和输出内容。',
		'/$defs/DatabaseLoggingConfig/properties/add': '通过 CEL 表达式计算并仅写入数据库的附加字段。',
		'/$defs/DatabaseLoggingConfig/properties/llm':
			'存储在数据库中的 LLM 详情级别。`metadata` 仅在专用负载表中记录请求元数据、用量、耗时和费用，不包含提示词或输出内容；`full` 还会一并捕获并存储提示词和输出内容。省略时保留旧行为：通过 CEL 表达式捕获的内容也会存入负载表。',
		'/$defs/DelayPolicy/properties/duration':
			'在请求转发到后端前注入的人为延迟。可配置为 `2s` 等时长字符串，或针对请求求值的 CEL 表达式——该表达式可返回时长（如 `duration("500ms")`）或按毫秒解释的数值（如用于概率延迟的 `random() < 0.1 ? 500 : 0`，或用于抖动的 `int(random() * 500)`）。计算结果小于等于 0 时不注入延迟。',
		'/$defs/DescriptorEntry/properties/cost':
			'cost 指定用于计算请求消耗的可选表达式。\n未设置时，`requests` 类型默认为 `1`，`tokens` 类型默认为 `llm.totalTokens`。\n若表达式求值失败，则跳过该描述符。\n`requests` 类型的消耗在请求处理阶段计算，`tokens` 类型的消耗在请求完成后计算。',
		'/$defs/DescriptorEntry/properties/entries':
			'描述符的键/值条目。值是根据请求求值的 CEL 表达式。',
		'/$defs/DescriptorEntry/properties/limitOverride':
			'limitOverride 指定用于动态决定请求限流阈值的可选表达式，并告知远程服务对该请求应用何种限流规则。\n注意：此字段不用于指定请求的消耗（请求消耗由 `cost` 字段指定）。\n表达式结果必须为包含 `unit` 和 `requestsPerUnit` 键的映射，例如：`{"unit":"second","requestsPerUnit":100}`。\n有效单位：second、minute、hour、day、month、year。\n若表达式求值失败，则跳过该描述符。',
		'/$defs/DescriptorEntry/properties/type': '指定此描述符对请求数还是 LLM Token 用量进行限流。',
		'/$defs/DetectJailbreakConfig': 'Detect Jailbreak API 配置。',
		'/$defs/DetectJailbreakConfig/properties/apiVersion':
			'要使用的 API 版本（默认："2024-02-15-preview"）',
		'/$defs/DirectResponse/properties/body': '按字节编码的静态响应体。',
		'/$defs/DirectResponse/properties/bodyExpression': '用于计算响应体的 CEL 表达式。',
		'/$defs/DirectResponse/properties/headers': '通过 CEL 表达式计算生成的响应头。',
		'/$defs/DirectResponse/properties/status': '要返回的 HTTP 状态码。',
		'/$defs/Discovery/oneOf/0': '使用本地模型目录展开通配符模型名称。',
		'/$defs/Discovery/oneOf/1': '直接列出已配置的模型名称，不展开通配符。',
		'/$defs/DnsLookupFamily':
			'控制 DNS 解析器在建立上游（后端）连接时查询的 IP 地址族。\n\n底层映射到 hickory_resolver 的 `LookupIpStrategy`。\n\n可通过 `DNS_LOOKUP_FAMILY` 环境变量或配置文件中的 `dns.lookupFamily` 字段进行设置。\n\n参见：<https://www.envoyproxy.io/docs/envoy/latest/api-v3/config/cluster/v3/cluster.proto#enum-config-cluster-v3-cluster-dnslookupfamily>',
		'/$defs/DnsLookupFamily/oneOf/0': '并行查询 A 和 AAAA 记录并使用全部结果。',
		'/$defs/DnsLookupFamily/oneOf/1':
			'根据 `enable_ipv6` 设置自动选择。启用 IPv6 时行为等同于 `V4Preferred`；否则为 `V4Only`。',
		'/$defs/DnsLookupFamily/oneOf/2': '同时查询 A 和 AAAA 记录，两者均可用时优先使用 IPv4 地址。',
		'/$defs/DnsLookupFamily/oneOf/3': '仅查询 A（IPv4）记录。',
		'/$defs/DnsLookupFamily/oneOf/4': '仅查询 AAAA（IPv6）记录。',
		'/$defs/EccCurve': '用于工作负载密钥与 CSR 签名的椭圆曲线。',
		'/$defs/EgressActorResolution': '在接收 CONNECT 隧道前校验 Actor 身份。',
		'/$defs/EgressActorResolution/oneOf/0':
			'服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/EgressActorResolution/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/EgressActorResolution/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/EgressActorResolution/oneOf/1': '主机名或 IP 地址',
		'/$defs/EgressActorResolution/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/EgressActorResolution/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/EgressActorResolution/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/ExtAuthz': '支持 `retry` 的 HTTP 外部调用后端引用。',
		'/$defs/ExtAuthz/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/ExtAuthz/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/ExtAuthz/oneOf/0/properties/service/properties/port': '要路由至目标服务的端口。',
		'/$defs/ExtAuthz/oneOf/1': '主机名或 IP 地址',
		'/$defs/ExtAuthz/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/ExtAuthz/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/ExtAuthz/properties/cache':
			'使用 CEL 表达式作为缓存键来缓存授权结果。\n警告：此功能的安全性取决于缓存键能否准确覆盖服务端决策所依赖的所有字段。例如，若服务端依据请求头 A 返回不同结果，但缓存键仅包含请求头 B，用户可能会错误命中缓存。\nTTL 会在授权响应应用到请求之后再进行求值。',
		'/$defs/ExtAuthz/properties/failureMode': '授权服务不可用或返回错误时的行为。',
		'/$defs/ExtAuthz/properties/includeRequestBody': '向授权服务发送请求体的相关选项。',
		'/$defs/ExtAuthz/properties/includeRequestHeaders':
			'发送给授权服务的请求头。未设置时，gRPC 默认发送全部请求头，HTTP 默认仅发送 `Authorization`。',
		'/$defs/ExtAuthz/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/ExtAuthz/properties/protocol':
			'调用授权服务时使用的协议。除非该服务仅支持 HTTP，否则建议使用 gRPC。',
		'/$defs/ExtAuthzFailureMode/oneOf/0': '当授权服务无法做出判定时放行请求。',
		'/$defs/ExtAuthzFailureMode/oneOf/1': '当授权服务无法做出判定时拒绝请求。',
		'/$defs/ExtAuthzFailureMode/oneOf/2': '使用配置的 HTTP 状态码拒绝请求。',
		'/$defs/ExtAuthzProtocol/oneOf/0': '使用 gRPC 授权协议调用授权服务。',
		'/$defs/ExtAuthzProtocol/oneOf/0/properties/grpc/properties/context':
			'发送给授权服务的静态上下文值，映射到请求中的 `context_extensions` 字段。',
		'/$defs/ExtAuthzProtocol/oneOf/0/properties/grpc/properties/metadata':
			'通过 CEL 表达式计算并发送给授权服务的元数据值，映射到请求中的 `metadata_context.filter_metadata` 字段。若未设置且同时启用了 JWT 身份认证，为保持兼容性将自动设置 `envoy.filters.http.jwt_authn`。',
		'/$defs/ExtAuthzProtocol/oneOf/1': '使用 HTTP 调用授权服务。',
		'/$defs/ExtAuthzProtocol/oneOf/1/properties/http/properties/addRequestHeaders':
			'通过 CEL 表达式添加到授权请求的请求头。为空表示包含所有请求头。',
		'/$defs/ExtAuthzProtocol/oneOf/1/properties/http/properties/body':
			'用于计算授权请求体的 CEL 表达式。字符串与字节类型会直接使用，其他类型将编码为 JSON。设置此项后，将替代转发传入的原始请求体。',
		'/$defs/ExtAuthzProtocol/oneOf/1/properties/http/properties/includeResponseHeaders':
			'需要复制到后端请求中的授权响应头。',
		'/$defs/ExtAuthzProtocol/oneOf/1/properties/http/properties/metadata':
			'授权完成后在 `extauthz` 变量下暴露的元数据值。',
		'/$defs/ExtAuthzProtocol/oneOf/1/properties/http/properties/path':
			'用于计算授权请求路径的 CEL 表达式。',
		'/$defs/ExtAuthzProtocol/oneOf/1/properties/http/properties/redirect':
			'授权失败时用于计算重定向 URL 的 CEL 表达式。当授权服务返回未授权时，网关将重定向至该 URL，而非直接返回错误。',
		'/$defs/ExtProc/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/ExtProc/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/ExtProc/oneOf/0/properties/service/properties/port': '要路由至目标服务的端口。',
		'/$defs/ExtProc/oneOf/1': '主机名或 IP 地址',
		'/$defs/ExtProc/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/ExtProc/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/ExtProc/properties/failureMode': '外部处理服务不可用或返回错误时的行为。',
		'/$defs/ExtProc/properties/metadataContext':
			'发送给外部处理服务的附加元数据，映射到 ProcessingRequest 中的 `metadata_context.filter_metadata` 字段，支持动态 CEL 表达式。',
		'/$defs/ExtProc/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/ExtProc/properties/processingOptions': '控制将请求和响应的哪些部分发送给外部处理服务。',
		'/$defs/ExtProc/properties/requestAttributes':
			'映射到 ProcessingRequest 中的请求 `attributes` 字段，支持动态 CEL 表达式。',
		'/$defs/ExtProc/properties/responseAttributes':
			'映射到 ProcessingRequest 中的响应 `attributes` 字段，支持动态 CEL 表达式。',
		'/$defs/ExtProcFailureMode/oneOf/0': '当外部处理服务故障时拒绝请求。',
		'/$defs/ExtProcFailureMode/oneOf/1': '当外部处理服务故障时继续处理请求。',
		'/$defs/FailureMode/oneOf/0': '当处理器不可用时拒绝请求。',
		'/$defs/FailureMode/oneOf/1': '当处理器不可用时放行请求。',
		'/$defs/FileAccess':
			'限制配置 API 校验与 xDS 后端 TLS 允许访问的资源文件范围。\n\n按最长前缀匹配生效；若长度相同，则 `deny` 优先。',
		'/$defs/FileAccess/properties/allow':
			'允许访问的绝对路径前缀列表。为空时允许所有未被拒绝规则拦截的路径。',
		'/$defs/FileAccess/properties/deny':
			'除默认禁止前缀 `/dev`、`/proc` 和 `/sys` 外，额外禁止访问的绝对路径前缀列表。',
		'/$defs/FileInlineOrRemote/anyOf/0/properties/file': '用于读取值的磁盘文件路径。',
		'/$defs/FileOrInline/anyOf/0/properties/file': '用于读取值的磁盘文件路径。',
		'/$defs/FilterOrPolicy/properties/a2a': '将此流量标记为 A2A，以启用 A2A 协议处理与遥测。',
		'/$defs/FilterOrPolicy/properties/ai': '将此流量标记为 LLM 流量，以启用 LLM 处理能力。',
		'/$defs/FilterOrPolicy/properties/apiKey': '使用 API 密钥对传入请求进行身份认证。',
		'/$defs/FilterOrPolicy/properties/authorization': '传入 HTTP 请求的授权规则。',
		'/$defs/FilterOrPolicy/properties/backendAuth': '发送至后端的身份认证凭据。',
		'/$defs/FilterOrPolicy/properties/backendTLS': '连接后端时使用的 TLS 设置。',
		'/$defs/FilterOrPolicy/properties/backendTunnel': '连接后端时使用的隧道设置。',
		'/$defs/FilterOrPolicy/properties/basicAuth':
			'使用 htpasswd 用户数据库中的 Basic Auth 凭据对传入请求进行身份认证。',
		'/$defs/FilterOrPolicy/properties/buffer': '缓冲请求体和响应体。',
		'/$defs/FilterOrPolicy/properties/compression': '压缩响应内容并解压请求体。',
		'/$defs/FilterOrPolicy/properties/concurrencyLimit':
			'当前代理实例上按键统计的并发在途请求数限制。',
		'/$defs/FilterOrPolicy/properties/cors':
			'处理 CORS 预检请求，并为适用的请求附加所配置的 CORS 响应头。',
		'/$defs/FilterOrPolicy/properties/csrf':
			'通过对照所配置的允许来源校验请求来源，实现 CSRF 防护。',
		'/$defs/FilterOrPolicy/properties/delay': '在转发请求前注入人为延迟。',
		'/$defs/FilterOrPolicy/properties/directResponse': '直接返回所配置的响应，而不转发请求。',
		'/$defs/FilterOrPolicy/properties/extAuthz': '通过调用外部鉴权服务对传入请求进行授权。',
		'/$defs/FilterOrPolicy/properties/extProc': '将请求和响应数据发送至外部处理服务。',
		'/$defs/FilterOrPolicy/properties/jwtAuth': '使用 JWT Bearer 令牌对传入请求进行身份认证。',
		'/$defs/FilterOrPolicy/properties/localRateLimit':
			'传入请求的本地限流配置。每个网关实例独立执行各自的限流；如需跨实例共享限流配额，请配置远程限流服务。',
		'/$defs/FilterOrPolicy/properties/mcpAuthentication': '对 MCP 客户端进行身份认证。',
		'/$defs/FilterOrPolicy/properties/mcpAuthorization': 'MCP 请求的授权规则。',
		'/$defs/FilterOrPolicy/properties/mcpGuardrails':
			'用于 MCP 请求与响应的远程及进程内 CEL 策略处理器。',
		'/$defs/FilterOrPolicy/properties/oidc': '使用 OIDC 授权码流程对浏览器请求进行身份认证。',
		'/$defs/FilterOrPolicy/properties/remoteRateLimit': '传入请求的远程限流检查。',
		'/$defs/FilterOrPolicy/properties/requestHeaderModifier': '转发前修改请求头。',
		'/$defs/FilterOrPolicy/properties/requestMirror': '将匹配请求的副本镜像发送至另一个后端。',
		'/$defs/FilterOrPolicy/properties/requestRedirect': '直接返回重定向响应，而不转发请求。',
		'/$defs/FilterOrPolicy/properties/responseHeaderModifier': '返回客户端前修改响应头。',
		'/$defs/FilterOrPolicy/properties/retry': '重试符合条件的失败上游请求。',
		'/$defs/FilterOrPolicy/properties/substrateEgress':
			'强制执行在 CONNECT 阶段绑定的生效 Substrate 出口策略。',
		'/$defs/FilterOrPolicy/properties/substrateIngress':
			'在入口侧为动态路由后端解析 Substrate Actor 主机名。',
		'/$defs/FilterOrPolicy/properties/timeout': '设置请求超时限制。',
		'/$defs/FilterOrPolicy/properties/transformations':
			'修改请求头、响应头、请求体、响应体或元数据。',
		'/$defs/FilterOrPolicy/properties/urlRewrite': '转发前重写请求路径或 authority。',
		'/$defs/FrontendHTTP/properties/http1HeaderCase': 'HTTP/1 响应头的大小写处理方式。',
		'/$defs/FrontendHTTP/properties/http1IdleTimeout': '空闲 HTTP/1 连接可保持打开的最长时间。',
		'/$defs/FrontendHTTP/properties/http1MaxHeaders':
			'HTTP/1 请求允许包含的最大请求头数量。修改此值会导致性能下降，即使将其设得低于默认值 100 也是如此。',
		'/$defs/FrontendHTTP/properties/http2ConnectionWindowSize': 'HTTP/2 连接的流量控制窗口大小。',
		'/$defs/FrontendHTTP/properties/http2FrameSize': '最大 HTTP/2 帧大小。',
		'/$defs/FrontendHTTP/properties/http2KeepaliveInterval': 'HTTP/2 保活探测（ping）的发送间隔。',
		'/$defs/FrontendHTTP/properties/http2KeepaliveTimeout':
			'等待 HTTP/2 保活探测（ping）响应的超时时间。',
		'/$defs/FrontendHTTP/properties/http2MaxHeaderSize': 'HTTP/2 请求头的最大大小。',
		'/$defs/FrontendHTTP/properties/http2WindowSize': 'HTTP/2 流的流量控制窗口大小。',
		'/$defs/FrontendHTTP/properties/maxBufferSize':
			'前端可缓冲的最大请求体或响应体大小。默认为 2 MiB；请求进入 LLM 处理流程后默认为 32 MiB。',
		'/$defs/FrontendHTTP/properties/maxConcurrentRequests':
			'此绑定允许同时处理的并发 HTTP 请求数上限，涵盖 HTTP/1 请求和 HTTP/2 流。超出上限的请求会被立即拒绝。',
		'/$defs/FrontendHTTP/properties/maxConnectionDuration':
			'连接可保持打开的最长时间。超过该时长后，将在当前处理中的请求完成后优雅关闭连接。此配置有助于在扩缩容期间使负载均衡器后的流量分布更加均匀。',
		'/$defs/FrontendHTTP/properties/normalize':
			'在路由匹配前执行的路径规范化规则。规范化后的路径将用于路由匹配、策略评估及上游请求，访问日志中仍保留原始路径。',
		'/$defs/FrontendTCP/properties/keepalives': '下游连接的 TCP 保活设置。',
		'/$defs/FrontendTCP/properties/maxConnections':
			'此绑定允许的活跃下游连接数上限。超出上限的连接会被立即关闭。',
		'/$defs/FullLocalBackend/oneOf/0': '要路由到的上游主机名或 IP 地址。',
		'/$defs/FullLocalBackend/oneOf/1': '通过 CEL 表达式从请求元数据解析连接目标。',
		'/$defs/FullLocalBackend/oneOf/2': '路由到进程内管理服务，而非网络上游。',
		'/$defs/FullLocalBackend/properties/name': '此后端的标识符，供路由引用。',
		'/$defs/FullLocalBackend/properties/policies':
			'后端级策略，例如 TLS、身份认证、转换和健康检查。',
		'/$defs/GcpAuth/anyOf/0': '获取 ID 令牌',
		'/$defs/GcpAuth/anyOf/0/properties/audience':
			'令牌的受众（audience）。未设置时将使用目标主机名。',
		'/$defs/GcpAuth/anyOf/0/properties/credential':
			'兼容 ADC 的 Google 凭据 JSON。未设置时将使用环境凭据。',
		'/$defs/GcpAuth/anyOf/1': '获取访问令牌',
		'/$defs/GcpAuth/anyOf/1/properties/credential':
			'兼容 ADC 的 Google 凭据 JSON。未设置时将使用环境凭据。',
		'/$defs/GeminiProvider/properties/model': '发送给 Gemini 的模型 ID，将覆盖客户端请求中的模型。',
		'/$defs/GoogleModelArmor': 'Google Cloud Model Armor 集成配置。',
		'/$defs/GoogleModelArmor/properties/action':
			'决定是拒绝被标记的内容，还是仅进行观察。默认为 `reject`（强制执行）。',
		'/$defs/GoogleModelArmor/properties/failureMode':
			'当提供商不可达或返回错误时的行为。默认为 `failClosed`。',
		'/$defs/GoogleModelArmor/properties/location': 'GCP 区域（默认：us-central1）',
		'/$defs/GoogleModelArmor/properties/policies':
			'用于 GCP 身份认证的后端策略（可选，默认使用隐式 GCP 身份认证）',
		'/$defs/GoogleModelArmor/properties/projectId': 'GCP 项目 ID',
		'/$defs/GoogleModelArmor/properties/templateId': 'Model Armor 配置对应的模板 ID',
		'/$defs/HTTP/properties/maxConnectionDuration':
			'后端连接允许保持打开的最长时间。超过此时长的连接不会再复用于新请求，网关将建立新连接，同时不会中断处理中的请求。',
		'/$defs/HTTP/properties/requestTimeout': '单个后端 HTTP 请求允许的最长超时时间。',
		'/$defs/HTTP/properties/version': '连接后端时使用的 HTTP 版本。',
		'/$defs/HTTPHeaderCase/oneOf/0': '将 HTTP/1 头部名称编码为小写。',
		'/$defs/HTTPHeaderCase/oneOf/1': '在同一连接上编码响应时，保留原始 HTTP/1 请求头的大小写格式。',
		'/$defs/HeaderFilter':
			'针对请求头的允许/拒绝过滤器，行为与 ext_authz 一致：`allowed` 为空时转发所有请求头及全部伪请求头（`:authority`、`:method` 等）；非空时仅转发列出的请求头名称。`disallowed` 始终优先。普通请求头名称不区分大小写匹配，伪请求头则精确匹配。',
		'/$defs/HeaderFilter/properties/allowed': '允许转发的请求头；空列表表示转发所有请求头。',
		'/$defs/HeaderFilter/properties/disallowed': '需要丢弃的请求头；优先级高于允许列表。',
		'/$defs/HeaderMatch/properties/name': '要匹配的 HTTP 请求头或伪请求头名称（例如 `:method`）。',
		'/$defs/HeaderMatch/properties/value': '请求头值必须匹配的精确值或正则表达式。',
		'/$defs/HeaderModifier/properties/add': '要追加的请求或响应头（不替换现有值）。',
		'/$defs/HeaderModifier/properties/remove': '要移除的请求或响应头名称。',
		'/$defs/HeaderModifier/properties/set': '要设置的请求或响应头（会替换所有现有值）。',
		'/$defs/HeaderSendMode/oneOf/0': '将请求/响应头发送给外部处理服务。',
		'/$defs/HeaderSendMode/oneOf/1': '不将请求/响应头发送给外部处理服务。',
		'/$defs/HistogramMode/oneOf/0': '仅采集经典直方图桶。',
		'/$defs/HistogramMode/oneOf/1': '仅采集原生直方图桶。',
		'/$defs/HistogramMode/oneOf/2': '同时采集经典直方图桶与原生直方图桶。',
		'/$defs/HostRedirect/oneOf/0': '替换完整的 authority，包括主机及可选端口。',
		'/$defs/HostRedirect/oneOf/1': '仅替换主机，保留当前生效端口。',
		'/$defs/HostRedirect/oneOf/2': '仅替换端口。',
		'/$defs/HostRedirect/oneOf/3': '尽可能使用所选后端的主机名。',
		'/$defs/HostRedirect/oneOf/4': '保持 authority 不变。',
		'/$defs/InferenceRouting/properties/destinationMode': '如何使用端点选择器返回的目标地址。',
		'/$defs/InferenceRouting/properties/endpointPicker': '用于选择目标端点的端点选择器后端。',
		'/$defs/InferenceRoutingDestinationMode': '控制如何使用端点选择器选定的目标地址。',
		'/$defs/InferenceRoutingDestinationMode/oneOf/0':
			'要求选定的目标地址必须匹配 agentgateway 的本地服务端点。仅支持校验 IP 类型的目标地址，主机名类型将被拒绝。',
		'/$defs/InferenceRoutingDestinationMode/oneOf/1':
			'直接信任选定的目标地址，不执行本地端点校验。目标地址可以是 IP 地址或 DNS 主机名。',
		'/$defs/InternalBackend': '配置内部后端如何将代理请求映射到管理 API。',
		'/$defs/InternalBackend/anyOf/0': '使用请求当前的路径和查询参数，将请求转发到管理 API。',
		'/$defs/InternalBackend/anyOf/1': '将所有请求重写为此管理 API 路径，同时保留原始查询字符串。',
		'/$defs/JWTValidationOptions':
			'用于控制令牌中必须包含哪些声明的 JWT 校验选项。\n\n`required_claims` 集合指定在继续校验前，令牌载荷中必须存在的 RFC 7519 注册声明。仅支持以下值：`exp`、`nbf`、`aud`、`iss`、`sub`。底层 `jsonwebtoken` 库**不会**强制检查 `iat` 和 `jti` 等其他注册声明，且会静默忽略它们。\n\n此配置仅强制检查声明**是否存在**。已配置的签发者和非空受众列表会分别独立要求存在 `iss` 和 `aud` 声明；`exp`、`nbf` 等标准声明的值也会独立校验（例如，只要存在 `exp` 声明，无论此处如何配置，都会始终校验是否过期）。\n\n默认为 `["exp"]`。',
		'/$defs/JWTValidationOptions/properties/requiredClaims':
			'校验前令牌中必须存在的声明。仅强制检查 "exp"、"nbf"、"aud"、"iss"、"sub"，其他声明（包括 "iat" 和 "jti"）会被忽略。默认为 ["exp"]；设为空列表表示除已配置的签发者和受众所隐含的要求外，不附加额外声明要求。',
		'/$defs/JwtSignAuth':
			'为每个请求使用私钥签发短期 JWT 并发送至后端。适用于要求按请求提供密钥对 JWT（例如 Snowflake SQL API）而非静态凭据的上游服务。',
		'/$defs/JwtSignAuth/properties/alg': 'JWS 签名算法。默认为 RS256。',
		'/$defs/JwtSignAuth/properties/claims':
			'添加到每个令牌中的静态声明（例如 iss、sub、aud）。值可以是任意 JSON 值（如字符串、数字、布尔值或数组）。`iat`、`exp` 和 `nbf` 由签名器保留，无法在此配置。',
		'/$defs/JwtSignAuth/properties/kid': '可选的 JWS 密钥 ID 头部字段。',
		'/$defs/JwtSignAuth/properties/location':
			'签发后令牌的写入位置。默认为带 `Bearer ` 前缀的 Authorization 请求头。',
		'/$defs/JwtSignAuth/properties/signingKey':
			'PEM 编码的签名私钥（RSA 或 EC，需与 `alg` 匹配）。',
		'/$defs/JwtSignAuth/properties/ttl': '用于计算 `exp` 的令牌有效期。默认为 300s。',
		'/$defs/KV/properties/key': '发送到远程限流服务的描述符条目键。',
		'/$defs/KV/properties/value': '用于计算描述符条目值的 CEL 表达式。',
		'/$defs/KeepaliveConfig/properties/enabled': '在后端连接上启用 TCP 保活探测。默认为 true。',
		'/$defs/KeepaliveConfig/properties/interval': '连续两次保活探测之间的时间间隔。',
		'/$defs/KeepaliveConfig/properties/retries': '判定连接失效前允许的未确认探测次数。',
		'/$defs/KeepaliveConfig/properties/time': '发送首次保活探测前的连接空闲时长。',
		'/$defs/LLMRouteMatch/properties/headers': '条件模型路由需要匹配的请求头。',
		'/$defs/Limits/properties/context': '总上下文窗口大小，由输入和输出共享。',
		'/$defs/Limits/properties/input': '最大输入 Token 数（当其限制严于上下文窗口容量时指定）。',
		'/$defs/Limits/properties/output': '最大输出 Token 数。',
		'/$defs/ListenerSetTarget/properties/name': 'ListenerSet 资源的名称。',
		'/$defs/ListenerSetTarget/properties/namespace': 'ListenerSet 资源的命名空间。',
		'/$defs/ListenerSetTarget/properties/section': 'ListenerSet 中要定位的特定监听器。',
		'/$defs/ListenerTarget/properties/gatewayName': '此目标引用的网关名称。',
		'/$defs/ListenerTarget/properties/gatewayNamespace': '此目标引用的网关命名空间。',
		'/$defs/ListenerTarget/properties/listenerName':
			'网关内的特定监听器；未设置时以网关本身为目标。',
		'/$defs/ListenerTarget/properties/port': '要定位的目标端口，可替代 listener_name 使用。',
		'/$defs/LocalAIProviders/properties/providers': '此组中共同参与负载均衡的 LLM 提供商。',
		'/$defs/LocalAPIKey/anyOf/0/properties/allowedModels':
			'此密钥允许访问的模型匹配模式，将与向 `llm` 模型路由器请求的模型进行匹配。\n省略表示不附加额外限制；空列表表示拒绝所有模型。\n仅对由 `llm` 模型路由器处理的请求生效；使用 `ai` 后端的路由不会检查此项。\n对于虚拟模型，仅检查虚拟模型名称，而不检查其路由到的底层模型。\n仅检查请求的顶层模型，不检查提供商服务端工具（如 Anthropic advisor 工具）所使用的模型。',
		'/$defs/LocalAPIKey/anyOf/0/properties/budgets':
			'独立的后付费预算，在 LLM 响应完成后按实际用量扣费。若提供商未返回对应单位的用量或费用，本次请求不计费。',
		'/$defs/LocalAPIKey/anyOf/0/properties/key': '允许接受的 API 密钥值。',
		'/$defs/LocalAPIKey/anyOf/0/properties/metadata':
			'附加到使用此密钥完成身份认证的请求上的可选元数据。',
		'/$defs/LocalAPIKey/anyOf/1/properties/allowedModels':
			'此密钥允许访问的模型匹配模式，将与向 `llm` 模型路由器请求的模型进行匹配。\n省略表示不附加额外限制；空列表表示拒绝所有模型。\n仅对由 `llm` 模型路由器处理的请求生效；使用 `ai` 后端的路由不会检查此项。\n对于虚拟模型，仅检查虚拟模型名称，而不检查其路由到的底层模型。\n仅检查请求的顶层模型，不检查提供商服务端工具（如 Anthropic advisor 工具）所使用的模型。',
		'/$defs/LocalAPIKey/anyOf/1/properties/budgets':
			'独立的后付费预算，在 LLM 响应完成后按实际用量扣费。若提供商未返回对应单位的用量或费用，本次请求不计费。',
		'/$defs/LocalAPIKey/anyOf/1/properties/keyHash':
			'允许接受的 API 密钥值的 SHA-256 哈希，格式为 `sha256:<hex>`。',
		'/$defs/LocalAPIKey/anyOf/1/properties/metadata':
			'附加到使用此密钥完成身份认证的请求上的可选元数据。',
		'/$defs/LocalAPIKeys/properties/keys': '此策略接受的 API 密钥列表。',
		'/$defs/LocalAPIKeys/properties/location': '从传入请求中读取 API 密钥的位置。',
		'/$defs/LocalAPIKeys/properties/mode': '控制请求是否必须携带有效的 API 密钥。',
		'/$defs/LocalAgentCoreBackend/properties/agentRuntimeArn':
			'Bedrock AgentCore 运行时的 ARN（arn:aws:bedrock-agentcore:REGION:ACCOUNT:runtime/ID）。',
		'/$defs/LocalAgentCoreBackend/properties/qualifier':
			'调用 AgentCore 运行时所用的端点限定符（版本或别名）。',
		'/$defs/LocalAttachedRoute/properties/backends': '此路由用于转发流量的加权后端列表。',
		'/$defs/LocalAttachedRoute/properties/gateways':
			'gateways 将此路由挂载到命名网关或网关监听器，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。未设置时使用名为 default 的默认网关。',
		'/$defs/LocalAttachedRoute/properties/hostnames': '支持通配符',
		'/$defs/LocalAttachedRoute/properties/matches':
			'用于匹配此路由的条件（路径、方法、请求头和查询参数）。',
		'/$defs/LocalAttachedRoute/properties/name': '此路由的标识名称。',
		'/$defs/LocalAttachedRoute/properties/namespace': '限定此路由作用域的命名空间。',
		'/$defs/LocalAttachedRoute/properties/policies': '在选择后端之前应用的路由级策略。',
		'/$defs/LocalAttachedRoute/properties/ruleName': '此路由内的特定规则名称。',
		'/$defs/LocalAttachedTCPRoute/properties/backends': '此 TCP 路由将流量转发到的加权后端。',
		'/$defs/LocalAttachedTCPRoute/properties/gateways':
			'gateways 将此路由挂载到命名 TCP/TLS 网关或网关监听器，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。未设置时使用名为 default 的默认网关。',
		'/$defs/LocalAttachedTCPRoute/properties/hostnames': '支持通配符',
		'/$defs/LocalAttachedTCPRoute/properties/name': '此路由的标识名称。',
		'/$defs/LocalAttachedTCPRoute/properties/namespace': '限定此路由作用域的命名空间。',
		'/$defs/LocalAttachedTCPRoute/properties/policies': '应用于此路由流量的 TCP 级策略。',
		'/$defs/LocalAttachedTCPRoute/properties/ruleName': '此路由内的特定规则名称。',
		'/$defs/LocalBackendPolicies/properties/a2a': '将此流量标记为 A2A，以启用 A2A 协议处理与遥测。',
		'/$defs/LocalBackendPolicies/properties/ai': '将此流量标记为 LLM 流量，以启用 LLM 处理能力。',
		'/$defs/LocalBackendPolicies/properties/authorization':
			'选定此后端后对传入请求进行授权。该策略在后端身份认证及后端请求修改（如 URL 重写、请求头修改和转换）之前执行。',
		'/$defs/LocalBackendPolicies/properties/backendAuth': '发送至此后端的身份认证凭据。',
		'/$defs/LocalBackendPolicies/properties/backendTLS': '连接此后端时使用的 TLS 设置。',
		'/$defs/LocalBackendPolicies/properties/backendTunnel': '连接此后端时使用的隧道设置。',
		'/$defs/LocalBackendPolicies/properties/extAuthz':
			'选定此后端后，通过调用外部鉴权服务对传入请求进行授权。',
		'/$defs/LocalBackendPolicies/properties/health':
			'检测不健康的后端响应，并临时移除不健康的端点。',
		'/$defs/LocalBackendPolicies/properties/http': '此后端的 HTTP 协议设置。',
		'/$defs/LocalBackendPolicies/properties/inferenceRouting':
			'在转发到此后端前，通过端点选择器为请求选择目标端点。',
		'/$defs/LocalBackendPolicies/properties/mcpAuthorization': 'MCP 请求的授权规则。',
		'/$defs/LocalBackendPolicies/properties/mcpGuardrails':
			'用于 MCP 请求与响应的远程及进程内 CEL 策略处理器。',
		'/$defs/LocalBackendPolicies/properties/requestHeaderModifier': '转发至此后端前修改请求头。',
		'/$defs/LocalBackendPolicies/properties/requestRedirect':
			'返回重定向响应，而非将请求转发至此后端。',
		'/$defs/LocalBackendPolicies/properties/responseHeaderModifier': '修改此后端返回的响应头。',
		'/$defs/LocalBackendPolicies/properties/sessionAffinity':
			'根据 CEL 表达式提取的请求值实现尽力而为的会话亲和性。具有相同值的请求会稳定地负载均衡到同一健康服务端点或 AI 提供商，但在可用后端发生变化时可能会重新映射。',
		'/$defs/LocalBackendPolicies/properties/tcp': '此后端的 TCP 协议设置。',
		'/$defs/LocalBackendPolicies/properties/transformations': '修改此后端的请求与响应数据。',
		'/$defs/LocalBackendTLS/properties/alpn': '向后端声明支持的 ALPN 协议列表。',
		'/$defs/LocalBackendTLS/properties/cert': '向后端提供的客户端证书文件。',
		'/$defs/LocalBackendTLS/properties/hostname': '用于 TLS 校验和 SNI 的服务器名称。',
		'/$defs/LocalBackendTLS/properties/insecure': '跳过后端连接的证书信任校验。',
		'/$defs/LocalBackendTLS/properties/insecureHost': '跳过后端证书的主机名校验。',
		'/$defs/LocalBackendTLS/properties/key': '客户端证书对应的私钥文件。',
		'/$defs/LocalBackendTLS/properties/keyExchangeGroups': '允许用于 TLS 协商的密钥交换组。',
		'/$defs/LocalBackendTLS/properties/root': '用于校验后端证书的根证书包。',
		'/$defs/LocalBackendTLS/properties/spiffe':
			'从 SPIFFE Workload API 获取网关的客户端身份与信任根证书。\n与 `cert`/`key`/`root`/`insecure`/`insecureHost` 互斥，不可同时设置。\n可通过 `subjectAltNames` 校验上游 DNS 名称或 SPIFFE ID（例如 `spiffe://td/ns/foo/sa/bar`）。\n仅 SPIFFE ID 会选择额外信任域的 Workload API 信任包，DNS 名称不会。\n后端证书必须匹配所列 SAN 之一；若省略 `subjectAltNames`，则接受来自网关本地信任域的任意 SVID。',
		'/$defs/LocalBackendTLS/properties/subjectAltNames': '后端证书额外接受的主题备用名称（SAN）。',
		'/$defs/LocalBasicAuth/properties/authorizationLocation':
			'从传入请求中读取 Basic Auth 凭据的位置。',
		'/$defs/LocalBasicAuth/properties/htpasswd':
			'htpasswd 格式的用户数据库，支持内联配置或从文件加载。',
		'/$defs/LocalBasicAuth/properties/mode': '控制请求是否必须携带有效的 Basic Auth 凭据。',
		'/$defs/LocalBasicAuth/properties/realm':
			'凭据缺失或无效时，在 `WWW-Authenticate` 响应头中返回的 realm 值。',
		'/$defs/LocalBind/properties/listeners':
			'绑定到此端口的具名监听器列表，各监听器可使用不同的协议和 TLS 配置。',
		'/$defs/LocalBind/properties/mode':
			'控制此绑定是否打开操作系统监听套接字。默认为 `standard`（实际绑定端口）。\n设为 `internal` 可创建不绑定套接字的仅路由绑定。',
		'/$defs/LocalBind/properties/port':
			'要绑定的端口。对于内部通配符绑定（通过进程内路由服务任意目标端口），可省略此项。除非 `mode` 为 `internal`，否则必须指定数字端口。',
		'/$defs/LocalBind/properties/protocol':
			'整个绑定的协议处理方式。省略时根据监听器配置自动推断。',
		'/$defs/LocalBind/properties/tunnelProtocol':
			'用于为后端连接建立隧道的协议，例如 Direct 或 HBONE。',
		'/$defs/LocalBindProtocol/oneOf/1':
			'实验性功能：根据每个连接的首字节自动检测 TLS、明文 HTTP 或不透明 TCP，并选择相应的监听器。建议尽可能显式指定协议。AUTO 要求使用客户端先发送数据且类似 TLS 或 HTTP 请求的不透明协议。',
		'/$defs/LocalConditionalPolicies_ConcurrencyLimit/properties/conditional':
			'条件策略条目。未设置条件的条目必须作为最终回退项。',
		'/$defs/LocalConditionalPolicies_DirectResponse/properties/conditional':
			'条件策略条目。未设置条件的条目必须作为最终回退项。',
		'/$defs/LocalConditionalPolicies_ExtAuthz/properties/conditional':
			'条件策略条目。未设置条件的条目必须作为最终回退项。',
		'/$defs/LocalConditionalPolicies_ExtProc/properties/conditional':
			'条件策略条目。未设置条件的条目必须作为最终回退项。',
		'/$defs/LocalConditionalPolicies_LocalTransformationConfig/properties/conditional':
			'条件策略条目。未设置条件的条目必须作为最终回退项。',
		'/$defs/LocalConditionalPolicies_RateLimitSpec/properties/conditional':
			'条件策略条目。未设置条件的条目必须作为最终回退项。',
		'/$defs/LocalConditionalPolicies_RemoteRateLimit/properties/conditional':
			'条件策略条目。未设置条件的条目必须作为最终回退项。',
		'/$defs/LocalConditionalPolicy_ConcurrencyLimit': '限制单个键同时处于处理中的并发请求数。',
		'/$defs/LocalConditionalPolicy_ConcurrencyLimit/properties/condition':
			'仅当条件的求值结果为 true 时才执行此策略；未设置时，该策略作为回退策略。',
		'/$defs/LocalConditionalPolicy_ConcurrencyLimit/properties/key':
			'用于选择计数器的 CEL 表达式，例如 `jwt.sub` 或 `jwt.sub + "/" + llm.requestModel`。每个不同的值对应独立的计数器；未携带键、键为空或键无法求值的请求共用同一个计数器。',
		'/$defs/LocalConditionalPolicy_ConcurrencyLimit/properties/limit':
			'每个键允许的最大并发在途请求数。超出限制的请求将被拒绝并返回 429 状态码。',
		'/$defs/LocalConditionalPolicy_DirectResponse/properties/body': '按字节编码的静态响应体。',
		'/$defs/LocalConditionalPolicy_DirectResponse/properties/bodyExpression':
			'用于计算响应体的 CEL 表达式。',
		'/$defs/LocalConditionalPolicy_DirectResponse/properties/condition':
			'仅当条件的求值结果为 true 时才执行此策略；未设置时，该策略作为回退策略。',
		'/$defs/LocalConditionalPolicy_DirectResponse/properties/headers':
			'通过 CEL 表达式计算生成的响应头。',
		'/$defs/LocalConditionalPolicy_DirectResponse/properties/status': '要返回的 HTTP 状态码。',
		'/$defs/LocalConditionalPolicy_ExtAuthz': '支持 `retry` 的 HTTP 外部调用后端引用。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/oneOf/0':
			'服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/oneOf/1': '主机名或 IP 地址',
		'/$defs/LocalConditionalPolicy_ExtAuthz/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/LocalConditionalPolicy_ExtAuthz/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/properties/cache':
			'使用 CEL 表达式作为缓存键来缓存授权结果。\n警告：此功能的安全性取决于缓存键能否准确覆盖服务端决策所依赖的所有字段。例如，若服务端依据请求头 A 返回不同结果，但缓存键仅包含请求头 B，用户可能会错误命中缓存。\nTTL 会在授权响应应用到请求之后再进行求值。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/properties/condition':
			'仅当条件的求值结果为 true 时才执行此策略；未设置时，该策略作为回退策略。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/properties/failureMode':
			'授权服务不可用或返回错误时的行为。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/properties/includeRequestBody':
			'向授权服务发送请求体的相关选项。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/properties/includeRequestHeaders':
			'发送给授权服务的请求头。未设置时，gRPC 默认发送全部请求头，HTTP 默认仅发送 `Authorization`。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/LocalConditionalPolicy_ExtAuthz/properties/protocol':
			'调用授权服务时使用的协议。除非该服务仅支持 HTTP，否则建议使用 gRPC。',
		'/$defs/LocalConditionalPolicy_ExtProc/oneOf/0':
			'服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/LocalConditionalPolicy_ExtProc/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/LocalConditionalPolicy_ExtProc/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/LocalConditionalPolicy_ExtProc/oneOf/1': '主机名或 IP 地址',
		'/$defs/LocalConditionalPolicy_ExtProc/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/LocalConditionalPolicy_ExtProc/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/LocalConditionalPolicy_ExtProc/properties/condition':
			'仅当条件的求值结果为 true 时才执行此策略；未设置时，该策略作为回退策略。',
		'/$defs/LocalConditionalPolicy_ExtProc/properties/failureMode':
			'外部处理服务不可用或返回错误时的行为。',
		'/$defs/LocalConditionalPolicy_ExtProc/properties/metadataContext':
			'发送给外部处理服务的附加元数据，映射到 ProcessingRequest 中的 `metadata_context.filter_metadata` 字段，支持动态 CEL 表达式。',
		'/$defs/LocalConditionalPolicy_ExtProc/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/LocalConditionalPolicy_ExtProc/properties/processingOptions':
			'控制将请求和响应的哪些部分发送给外部处理服务。',
		'/$defs/LocalConditionalPolicy_ExtProc/properties/requestAttributes':
			'映射到 ProcessingRequest 中的请求 `attributes` 字段，支持动态 CEL 表达式。',
		'/$defs/LocalConditionalPolicy_ExtProc/properties/responseAttributes':
			'映射到 ProcessingRequest 中的响应 `attributes` 字段，支持动态 CEL 表达式。',
		'/$defs/LocalConditionalPolicy_LocalTransformationConfig/properties/condition':
			'仅当条件的求值结果为 true 时才执行此策略；未设置时，该策略作为回退策略。',
		'/$defs/LocalConditionalPolicy_LocalTransformationConfig/properties/request':
			'在转发请求前对其进行转换。',
		'/$defs/LocalConditionalPolicy_LocalTransformationConfig/properties/response':
			'在返回响应前对其进行转换。',
		'/$defs/LocalConditionalPolicy_RateLimitSpec/properties/condition':
			'仅当条件的求值结果为 true 时才执行此策略；未设置时，该策略作为回退策略。',
		'/$defs/LocalConditionalPolicy_RateLimitSpec/properties/fillInterval': '本地令牌桶的补充间隔。',
		'/$defs/LocalConditionalPolicy_RateLimitSpec/properties/key':
			'用于选择令牌桶的 CEL 表达式，例如按用户限流可使用 `jwt.sub`，按团队限流可使用 `jwt.team`。每个不同的值都会分配独立的令牌桶并应用上述限制；未携带键或键无法求值的请求共用同一个令牌桶。令牌桶仅在单个代理实例本地生效，每条规则保留的令牌桶数量有上限，超出时会淘汰最少使用的令牌桶。',
		'/$defs/LocalConditionalPolicy_RateLimitSpec/properties/maxTokens':
			'本地令牌桶可累积的最大令牌数。',
		'/$defs/LocalConditionalPolicy_RateLimitSpec/properties/tokensPerFill':
			'每个补充间隔向本地令牌桶补充的令牌数。',
		'/$defs/LocalConditionalPolicy_RateLimitSpec/properties/type':
			'指定此限流规则按请求数还是按 LLM Token 用量计数。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/oneOf/0':
			'服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/oneOf/1': '主机名或 IP 地址',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/properties/condition':
			'仅当条件的求值结果为 true 时才执行此策略；未设置时，该策略作为回退策略。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/properties/descriptors':
			'发送到远程限流服务的描述符列表。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/properties/domain':
			'发送到远程限流服务的限流域。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/properties/failureMode':
			'当远程限流服务不可用或返回错误时的行为。默认为 failClosed，即服务故障时拒绝请求并返回 500 状态码。',
		'/$defs/LocalConditionalPolicy_RemoteRateLimit/properties/policies':
			'连接该服务时使用的后端策略。',
		'/$defs/LocalEviction':
			'本地配置中的驱逐子策略，以字符串形式定义时长，结构与 `Eviction` 保持一致。',
		'/$defs/LocalEviction/properties/consecutiveFailures': '触发驱逐前所需的连续不健康响应次数。',
		'/$defs/LocalEviction/properties/duration': '不健康后端的临时驱逐时长。',
		'/$defs/LocalEviction/properties/healthThreshold':
			'健康评分阈值；当健康评分低于此值时，不健康响应将触发后端驱逐。',
		'/$defs/LocalEviction/properties/restoreHealth': '后端解除驱逐时恢复的健康评分。',
		'/$defs/LocalFrontendPolicies/properties/accessLog': '请求访问日志设置。',
		'/$defs/LocalFrontendPolicies/properties/connect': '启用或禁用下游 HTTP CONNECT 处理。',
		'/$defs/LocalFrontendPolicies/properties/http': '处理传入 HTTP 请求的设置。',
		'/$defs/LocalFrontendPolicies/properties/logging': '请求访问日志设置。',
		'/$defs/LocalFrontendPolicies/properties/networkAuthorization':
			'用于下游网络连接的 CEL 授权策略。',
		'/$defs/LocalFrontendPolicies/properties/networkExtAuthz':
			'对每个下游网络连接执行一次 HTTP 外部鉴权。',
		'/$defs/LocalFrontendPolicies/properties/proxy':
			'在此网关或端口上启用下游 PROXY 协议处理，包括协议版本匹配，以及设置 PROXY 协议头为必需还是可选。',
		'/$defs/LocalFrontendPolicies/properties/proxyProtocol':
			'在此网关或端口上启用下游 PROXY 协议处理，包括协议版本匹配，以及设置 PROXY 协议头为必需还是可选。',
		'/$defs/LocalFrontendPolicies/properties/substrateEgressActorResolution':
			'在接收 CONNECT 隧道前校验发起请求的 Actor 身份。',
		'/$defs/LocalFrontendPolicies/properties/tcp': '处理传入 TCP 连接的设置。',
		'/$defs/LocalFrontendPolicies/properties/tls': '处理传入 TLS 连接的设置。',
		'/$defs/LocalFrontendPolicies/properties/tracing': '导出请求链路追踪的设置。',
		'/$defs/LocalGateway/properties/apiKey': '使用 API 密钥对传入请求进行身份认证。',
		'/$defs/LocalGateway/properties/authorization': '传入 HTTP 请求的授权规则。',
		'/$defs/LocalGateway/properties/basicAuth':
			'使用 htpasswd 用户数据库中的 Basic Auth 凭据对传入请求进行身份认证。',
		'/$defs/LocalGateway/properties/bindAddress':
			'bindAddress 指定监听的 IPv4 或 IPv6 地址，环回地址可使用 `127.0.0.1` 或 `::1`。省略时监听所有网络接口（启用 IPv6 的 Unix 系统默认监听 `::`，否则监听 `0.0.0.0`）。',
		'/$defs/LocalGateway/properties/cors':
			'处理 CORS 预检请求，并为适用的请求附加所配置的 CORS 响应头。',
		'/$defs/LocalGateway/properties/extAuthz': '通过调用外部鉴权服务对传入请求进行授权。',
		'/$defs/LocalGateway/properties/extProc': '将请求和响应数据发送至外部处理服务。',
		'/$defs/LocalGateway/properties/jwtAuth': '使用 JWT Bearer 令牌对传入请求进行身份认证。',
		'/$defs/LocalGateway/properties/listeners':
			'listeners 在此网关下定义多个命名监听器。设置此项后，顶层网关上仅可配置 `port` 和 `bindAddress`。',
		'/$defs/LocalGateway/properties/oidc': '使用 OIDC 授权码流程对浏览器请求进行身份认证。',
		'/$defs/LocalGateway/properties/port': 'port 指定此网关监听的端口。',
		'/$defs/LocalGateway/properties/protocol':
			'protocol 控制此网关接受 HTTP/HTTPS 路由还是 TCP/TLS 路由。省略时默认为 HTTP；配置了 tls 时默认为 HTTPS。',
		'/$defs/LocalGateway/properties/tls': 'tls 为此网关启用 HTTPS，不能与 `listeners` 同时配置。',
		'/$defs/LocalGateway/properties/transformations':
			'修改请求头、响应头、请求体、响应体或元数据。',
		'/$defs/LocalGatewayListener/properties/apiKey': '使用 API 密钥对传入请求进行身份认证。',
		'/$defs/LocalGatewayListener/properties/authorization': '传入 HTTP 请求的授权规则。',
		'/$defs/LocalGatewayListener/properties/basicAuth':
			'使用 htpasswd 用户数据库中的 Basic Auth 凭据对传入请求进行身份认证。',
		'/$defs/LocalGatewayListener/properties/cors':
			'处理 CORS 预检请求，并为适用的请求附加所配置的 CORS 响应头。',
		'/$defs/LocalGatewayListener/properties/extAuthz': '通过调用外部鉴权服务对传入请求进行授权。',
		'/$defs/LocalGatewayListener/properties/extProc': '将请求和响应数据发送至外部处理服务。',
		'/$defs/LocalGatewayListener/properties/hostname':
			'Hostname 定义此监听器提供服务的主机名，支持通配符，便于为不同域名配置各自的 TLS 证书与参数。未设置时匹配所有域名（隐式通配符）。',
		'/$defs/LocalGatewayListener/properties/jwtAuth':
			'使用 JWT Bearer 令牌对传入请求进行身份认证。',
		'/$defs/LocalGatewayListener/properties/name':
			'name 用于标识此监听器，供 `gateways: gateway-name/listener-name` 等网关引用使用。',
		'/$defs/LocalGatewayListener/properties/oidc': '使用 OIDC 授权码流程对浏览器请求进行身份认证。',
		'/$defs/LocalGatewayListener/properties/protocol':
			'protocol 控制此监听器接受 HTTP/HTTPS 路由还是 TCP/TLS 路由。省略时默认为 HTTP；配置了 tls 时默认为 HTTPS。',
		'/$defs/LocalGatewayListener/properties/tls': 'tls 为此监听器启用 HTTPS。',
		'/$defs/LocalGatewayListener/properties/transformations':
			'修改请求头、响应头、请求体、响应体或元数据。',
		'/$defs/LocalGatewayPolicy/properties/apiKey': '使用 API 密钥对传入请求进行身份认证。',
		'/$defs/LocalGatewayPolicy/properties/authorization': '传入 HTTP 请求的授权规则。',
		'/$defs/LocalGatewayPolicy/properties/basicAuth':
			'使用 htpasswd 用户数据库中的 Basic Auth 凭据对传入请求进行身份认证。',
		'/$defs/LocalGatewayPolicy/properties/cors':
			'处理 CORS 预检请求，并为适用的请求附加所配置的 CORS 响应头。',
		'/$defs/LocalGatewayPolicy/properties/extAuthz': '通过调用外部鉴权服务对传入请求进行授权。',
		'/$defs/LocalGatewayPolicy/properties/extProc': '将请求和响应数据发送至外部处理服务。',
		'/$defs/LocalGatewayPolicy/properties/jwtAuth': '使用 JWT Bearer 令牌对传入请求进行身份认证。',
		'/$defs/LocalGatewayPolicy/properties/oidc': '使用 OIDC 授权码流程对浏览器请求进行身份认证。',
		'/$defs/LocalGatewayPolicy/properties/transformations':
			'修改请求头、响应头、请求体、响应体或元数据。',
		'/$defs/LocalHealthPolicy':
			'本地配置中的健康策略，以字符串形式定义 CEL 表达式并在编译后转换为运行时策略，其结构与 proto `Health` 消息保持一致。',
		'/$defs/LocalHealthPolicy/properties/eviction': '用于临时移除不健康后端的设置。',
		'/$defs/LocalHealthPolicy/properties/unhealthyExpression':
			'用于判定后端响应是否不健康的 CEL 表达式；求值为 `true` 时标记为不健康。未设置时，任何 5xx 响应或连接失败均视为不健康。',
		'/$defs/LocalJwtConfig/anyOf/0': '针对一个或多个可信令牌签发者校验 JWT。',
		'/$defs/LocalJwtConfig/anyOf/0/properties/location': '从传入请求中读取 JWT 的位置。',
		'/$defs/LocalJwtConfig/anyOf/0/properties/mode':
			'控制请求是否必须携带 JWT 以及如何处理校验失败。',
		'/$defs/LocalJwtConfig/anyOf/0/properties/preserveToken': '将校验通过的 JWT 保留在其原始位置。',
		'/$defs/LocalJwtConfig/anyOf/0/properties/providers': '受信任的签发者及其签名密钥。',
		'/$defs/LocalJwtConfig/anyOf/1': '针对单个可信令牌签发者校验 JWT。',
		'/$defs/LocalJwtConfig/anyOf/1/properties/audiences':
			'允许的令牌受众。非空列表要求 JWT 包含匹配的 `aud` 声明。',
		'/$defs/LocalJwtConfig/anyOf/1/properties/issuer':
			'预期的令牌签发者。JWT 的 `iss` 声明为必填项且必须匹配。',
		'/$defs/LocalJwtConfig/anyOf/1/properties/jwks':
			'用于校验令牌签名的 JSON Web 密钥集（JWKS），支持内联配置、从文件读取或远程获取。',
		'/$defs/LocalJwtConfig/anyOf/1/properties/jwtValidationOptions':
			'在令牌签名校验通过后强制检查的声明要求。',
		'/$defs/LocalJwtConfig/anyOf/1/properties/location': '从传入请求中读取 JWT 的位置。',
		'/$defs/LocalJwtConfig/anyOf/1/properties/mode':
			'控制请求是否必须携带 JWT 以及如何处理校验失败。',
		'/$defs/LocalJwtConfig/anyOf/1/properties/preserveToken': '将校验通过的 JWT 保留在其原始位置。',
		'/$defs/LocalLLMConditionalRouting/properties/targets':
			'targets 按顺序求值，首个命中的条件决定最终选用的模型。',
		'/$defs/LocalLLMConditionalTarget/properties/model':
			'model 按与客户端请求相同的通配符匹配规则在 llm.models 中解析。',
		'/$defs/LocalLLMConditionalTarget/properties/when':
			'仅当 when 表达式求值为 true 时才会选中此目标；仅在最后一个回退目标上可省略该字段。',
		'/$defs/LocalLLMConfig/properties/discovery':
			'discovery 控制 models 端点中的通配符展开方式。默认使用本地模型目录。',
		'/$defs/LocalLLMConfig/properties/gateways':
			'gateways 将 LLM 路由挂载到命名网关，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。省略此项且存在名为 `default` 的网关时，除非已设置 `port`，否则 LLM API 路由将自动挂载到该网关。',
		'/$defs/LocalLLMConfig/properties/models':
			'models 定义此网关可提供服务的模型集合。模型名称用于匹配用户请求中的模型；实际发送给上游 LLM 的模型 ID 可按模型单独覆盖。',
		'/$defs/LocalLLMConfig/properties/pathPrefix':
			'pathPrefix 将标准 LLM 端点挂载到此路径前缀下（例如 /foo/v1/messages）。默认挂载在根路径。非空前缀必须以 `/` 开头，末尾斜杠会被忽略；在模型路由前会剥离此前缀。',
		'/$defs/LocalLLMConfig/properties/policies':
			'policies 定义在选择模型前用于处理传入请求的策略。',
		'/$defs/LocalLLMConfig/properties/port':
			'port 定义用于提供 LLM 路由服务的端口。已弃用，请改用 `gateways`。',
		'/$defs/LocalLLMConfig/properties/providers':
			'providers 定义可供模型引用的可复用 LLM 提供商默认配置。',
		'/$defs/LocalLLMConfig/properties/tls':
			'tls 定义使用 `port` 提供 LLM 路由服务时的 TLS 设置。已弃用，请改用 `gateways`。',
		'/$defs/LocalLLMConfig/properties/virtualModels':
			'virtualModels 定义网关对外提供的一组虚拟模型。模型名称用于匹配用户请求中的模型；与 `models` 字段不同，虚拟模型会根据配置的路由逻辑动态路由至 `models` 中的某个具体模型。',
		'/$defs/LocalLLMFailoverRouting/properties/targets':
			'targets 按优先级分组，优先尝试数值较小的优先级组。',
		'/$defs/LocalLLMFailoverTarget/properties/model':
			'model 按与客户端请求相同的通配符匹配规则在 llm.models 中解析。',
		'/$defs/LocalLLMFailoverTarget/properties/priority':
			'priority 用于为故障转移目标划分优先级组；数值越小，优先级越高。',
		'/$defs/LocalLLMModels/properties/auth': 'auth 用于配置连接 LLM 提供商时的身份认证。',
		'/$defs/LocalLLMModels/properties/authorization':
			'authorization 用于配置发往此模型请求的 HTTP 授权规则。',
		'/$defs/LocalLLMModels/properties/backendTLS': 'tls 用于配置连接 LLM 提供商时使用的 TLS。',
		'/$defs/LocalLLMModels/properties/backendTunnel':
			'backendTunnel 用于配置连接 LLM 提供商时使用的隧道。',
		'/$defs/LocalLLMModels/properties/defaults':
			'defaults 用于设置请求默认值，仅在请求体中缺少相应字段时写入。如需在字段已存在时仍强制覆盖，请使用 `overrides`。',
		'/$defs/LocalLLMModels/properties/displayName':
			'displayName 是在界面中替代 name 显示的可选标签，不影响模型匹配。',
		'/$defs/LocalLLMModels/properties/finalTransformation':
			'final_transformation 允许通过 CEL 表达式为请求设置字段值，并覆盖已有值。该转换在请求转换为提供商格式之后执行，适用于提供商特定的字段转换。',
		'/$defs/LocalLLMModels/properties/guardrails': '应用于请求或响应的安全护栏。',
		'/$defs/LocalLLMModels/properties/health': 'health 用于为此模型后端配置异常检测。',
		'/$defs/LocalLLMModels/properties/id':
			'id 是此模型配置条目的稳定标识；name 字段仍用作模型匹配模式。',
		'/$defs/LocalLLMModels/properties/matches':
			'matches 指定除匹配模型名称外，选用此模型还需满足的附加条件。',
		'/$defs/LocalLLMModels/properties/name':
			'name 是用于匹配用户请求的模型名称。若设置了 params.model，发往 LLM 提供商的请求将使用该值；否则沿用请求中传入的模型名称。',
		'/$defs/LocalLLMModels/properties/overrides': 'overrides 用于设置请求字段值，并覆盖已有值。',
		'/$defs/LocalLLMModels/properties/params': 'params 用于自定义出站请求的参数。',
		'/$defs/LocalLLMModels/properties/passthrough':
			'passthrough 控制请求的处理方式。默认情况下，系统会按需解析并转换请求；启用透传模式后，请求将原样转发且不作修改（可选通过 `detect` 进行检查）。在此模式下，请求必须使用提供商的原生格式。',
		'/$defs/LocalLLMModels/properties/promptCaching':
			'promptCaching 用于为支持提示词缓存的 LLM 提供商配置缓存点插入。',
		'/$defs/LocalLLMModels/properties/provider': '要连接的 LLM 提供商。',
		'/$defs/LocalLLMModels/properties/requestHeaders':
			'requestHeaders 用于修改发往 LLM 提供商的请求头。',
		'/$defs/LocalLLMModels/properties/requestTransformation':
			'requestTransformation 通过 CEL 表达式修改发往 LLM 提供商的 HTTP 请求（请求头、元数据等）。与设置 LLM 请求负载字段的 `transformation` 不同，此项直接作用于 HTTP 请求本身。',
		'/$defs/LocalLLMModels/properties/responseHeaders':
			'responseHeaders 用于修改 LLM 提供商返回的响应头。',
		'/$defs/LocalLLMModels/properties/tls': 'tls 用于配置连接 LLM 提供商时使用的 TLS。',
		'/$defs/LocalLLMModels/properties/transformation':
			'transformation 允许通过 CEL 表达式为请求设置字段值，并覆盖已有值。此项作用于 LLM 请求负载字段；如需修改 HTTP 请求（请求头、元数据等），请使用 `requestTransformation`。',
		'/$defs/LocalLLMModels/properties/visibility':
			'visibility 控制客户端是否可以直接请求此模型，而非仅能通过 `virtualModel` 调用。',
		'/$defs/LocalLLMParams/properties/apiKey':
			'附加到请求的 API 密钥。未设置时将自动从环境变量中读取。',
		'/$defs/LocalLLMParams/properties/awsRegion': 'Bedrock 提供商使用的 AWS 区域。',
		'/$defs/LocalLLMParams/properties/azureApiVersion': '适用于 Azure：要使用的 API 版本。',
		'/$defs/LocalLLMParams/properties/azureProjectName':
			'适用于 Azure：Foundry 项目名称（foundry 资源类型必需）。',
		'/$defs/LocalLLMParams/properties/azureResourceName': '适用于 Azure：部署对应的资源名称。',
		'/$defs/LocalLLMParams/properties/azureResourceType':
			'适用于 Azure：Azure 端点类型（openAI 或 foundry）。',
		'/$defs/LocalLLMParams/properties/baseUrl':
			'上游提供商的基础 URL。对于 https URL，会自动展开为 hostOverride、pathPrefix 和 tls。URL 中的路径将作为上游基础路径（省略时默认为 /），提供商专用的端点路径会追加其后。例如，`https://api.openai.com/v1` 会将补全请求发送至 `/v1/chat/completions`，而 `https://api.openai.com` 则发送至 `/chat/completions`。',
		'/$defs/LocalLLMParams/properties/bedrockEndpointPreference':
			'优先使用的 Bedrock 端点类型（Runtime 或 Mantle）。',
		'/$defs/LocalLLMParams/properties/hostOverride': '覆盖此提供商的上游主机。',
		'/$defs/LocalLLMParams/properties/model':
			'发送给提供商的模型名称。未设置时，沿用客户端请求中的模型名称。',
		'/$defs/LocalLLMParams/properties/pathOverride': '覆盖此提供商的上游路径。',
		'/$defs/LocalLLMParams/properties/pathPrefix': '覆盖此提供商的默认基础路径前缀。',
		'/$defs/LocalLLMParams/properties/tokenize': '是否在将请求转发到上游前执行分词。',
		'/$defs/LocalLLMParams/properties/vertexProject':
			'Vertex AI 提供商使用的 Google Cloud 项目 ID。',
		'/$defs/LocalLLMParams/properties/vertexRegion': 'Vertex AI 提供商使用的 Google Cloud 区域。',
		'/$defs/LocalLLMPassthrough/oneOf/0':
			'透传请求，并尽可能提取 LLM 遥测数据与限流所需的输入信息。',
		'/$defs/LocalLLMPassthrough/oneOf/1': '直接透传请求，不将其解析为 LLM 流量。',
		'/$defs/LocalLLMPolicy/properties/apiKey': '使用 API 密钥对传入请求进行身份认证。',
		'/$defs/LocalLLMPolicy/properties/authorization': '传入 HTTP 请求的授权规则。',
		'/$defs/LocalLLMPolicy/properties/basicAuth':
			'使用 htpasswd 用户数据库中的 Basic Auth 凭据对传入请求进行身份认证。',
		'/$defs/LocalLLMPolicy/properties/concurrencyLimit':
			'当前代理实例上按键统计的并发在途请求数限制。',
		'/$defs/LocalLLMPolicy/properties/cors':
			'处理 CORS 预检请求，并为适用的请求附加所配置的 CORS 响应头。',
		'/$defs/LocalLLMPolicy/properties/extAuthz': '通过调用外部鉴权服务对传入请求进行授权。',
		'/$defs/LocalLLMPolicy/properties/extProc': '将请求和响应数据发送至外部处理服务。',
		'/$defs/LocalLLMPolicy/properties/guardrails': '应用于所有已配置模型的安全护栏。',
		'/$defs/LocalLLMPolicy/properties/jwtAuth': '使用 JWT Bearer 令牌对传入请求进行身份认证。',
		'/$defs/LocalLLMPolicy/properties/localRateLimit':
			'传入请求的本地限流配置。每个网关实例独立执行各自的限流；如需跨实例共享限流配额，请配置远程限流服务。',
		'/$defs/LocalLLMPolicy/properties/oidc': '使用 OIDC 授权码流程对浏览器请求进行身份认证。',
		'/$defs/LocalLLMPolicy/properties/remoteRateLimit': '传入请求的远程限流检查。',
		'/$defs/LocalLLMPolicy/properties/retry': '重试符合条件的失败上游请求。',
		'/$defs/LocalLLMPolicy/properties/timeout': '设置请求超时限制。',
		'/$defs/LocalLLMPolicy/properties/transformations':
			'修改请求头、响应头、请求体、响应体或元数据。',
		'/$defs/LocalLLMProvider/properties/defaults':
			'defaults 定义提供商级策略默认值；模型级策略字段会覆盖这些默认值。',
		'/$defs/LocalLLMProvider/properties/name': 'name 供 llm.models[].provider.reference 引用。',
		'/$defs/LocalLLMProvider/properties/params': 'params 用于自定义发往此提供商的出站请求参数。',
		'/$defs/LocalLLMProvider/properties/provider': '要连接的 LLM 提供商。',
		'/$defs/LocalLLMProviderDefaults/properties/auth': '连接 LLM 提供商时使用的身份认证配置。',
		'/$defs/LocalLLMProviderDefaults/properties/backendTLS': '连接 LLM 提供商时使用的 TLS 配置。',
		'/$defs/LocalLLMProviderDefaults/properties/backendTunnel': '连接 LLM 提供商时使用的隧道配置。',
		'/$defs/LocalLLMProviderDefaults/properties/defaults':
			'当请求中尚不存在对应字段时设置的请求负载字段。',
		'/$defs/LocalLLMProviderDefaults/properties/health':
			'针对此提供商后端的异常检测与健康检查配置。',
		'/$defs/LocalLLMProviderDefaults/properties/overrides':
			'要设置的请求负载字段，将覆盖请求中已有的同名字段值。',
		'/$defs/LocalLLMProviderDefaults/properties/promptCaching':
			'面向支持提示词缓存的 LLM 提供商的缓存点插入配置。',
		'/$defs/LocalLLMProviderDefaults/properties/requestHeaders':
			'向 LLM 提供商发送请求时要添加、设置或移除的请求头。',
		'/$defs/LocalLLMProviderDefaults/properties/requestTransformation':
			'用于修改发往 LLM 提供商的 HTTP 请求（请求头、元数据等）的 CEL 表达式。与设置 LLM 请求负载字段的 `transformation` 不同，此项直接作用于 HTTP 请求本身。',
		'/$defs/LocalLLMProviderDefaults/properties/responseHeaders':
			'从 LLM 提供商返回响应时要添加、设置或移除的响应头。',
		'/$defs/LocalLLMProviderDefaults/properties/tls': '连接 LLM 提供商时使用的 TLS 配置。',
		'/$defs/LocalLLMProviderDefaults/properties/transformation':
			'用于计算请求负载字段并覆盖现有值的 CEL 表达式。',
		'/$defs/LocalLLMVirtualModel/properties/name': 'name 是客户端请求时使用的公开模型名称。',
		'/$defs/LocalLLMVirtualModel/properties/routing':
			'routing 为每个请求选择一个已配置的 LLM 模型后端。',
		'/$defs/LocalLLMVirtualModelRouting/properties/callout':
			'callout 通过调用外部 HTTP 服务来选择目标模型。',
		'/$defs/LocalLLMVirtualModelRouting/properties/conditional':
			'conditional 启用基于条件的目标模型选择。系统按顺序依次求值各个条件，直到找到最佳匹配项。',
		'/$defs/LocalLLMVirtualModelRouting/properties/failover':
			'failover 启用基于优先级的目标模型选择。在同一优先级内，系统结合健康状态与延迟的综合评分选出最佳提供商；若当前优先级中的所有模型均已降级，请求将自动切换至下一优先级组。',
		'/$defs/LocalLLMVirtualModelRouting/properties/weighted':
			'weighted 启用基于权重的目标模型选择。',
		'/$defs/LocalLLMWeightedRouting/properties/targets':
			'targets 为已存在的模型名称，或能被通配符模型条目匹配的名称。',
		'/$defs/LocalLLMWeightedTarget/properties/model':
			'model 按与客户端请求相同的通配符匹配规则在 llm.models 中解析。',
		'/$defs/LocalLLMWeightedTarget/properties/weight': '分配至此目标模型的相对流量比例。默认为 1。',
		'/$defs/LocalListener/properties/hostname': '支持通配符',
		'/$defs/LocalListener/properties/name':
			'此监听器的标识名称，可通过 `gateways: gateway-name/listener-name` 引用。',
		'/$defs/LocalListener/properties/namespace': '限定此监听器作用域的命名空间。',
		'/$defs/LocalListener/properties/policies': '应用于此监听器所有流量的网关级策略。',
		'/$defs/LocalListener/properties/protocol':
			'此监听器接受的协议：HTTP、HTTPS、TCP、TLS、UDP 或 HBONE。',
		'/$defs/LocalListener/properties/routes': '直接附加到此监听器的 HTTP 路由。',
		'/$defs/LocalListener/properties/tcpRoutes': '直接附加到此监听器的 TCP 路由。',
		'/$defs/LocalListener/properties/tls': '与 HTTPS 和 TLS 协议配合使用的 TLS 配置。',
		'/$defs/LocalListener/properties/udpRoutes': '直接附加到此监听器的 UDP 路由。',
		'/$defs/LocalMcpAuthentication/properties/audiences':
			'允许的令牌受众，与 JWT 的 `aud` 声明进行匹配。未设置时将禁用受众校验。',
		'/$defs/LocalMcpAuthentication/properties/authorizationLocation':
			'从传入的 MCP 请求中读取 JWT 的位置。',
		'/$defs/LocalMcpAuthentication/properties/clientId':
			'在需要时向 MCP 客户端公布的 OAuth 客户端 ID。',
		'/$defs/LocalMcpAuthentication/properties/clientSecret':
			'为机密客户端代理令牌请求时注入的 OAuth 客户端密钥。目前由 `entra` 提供商使用，其 Web 平台应用注册要求在令牌端点提供客户端密钥。',
		'/$defs/LocalMcpAuthentication/properties/issuer':
			'预期的令牌签发者，与 JWT 的 `iss` 声明进行匹配。',
		'/$defs/LocalMcpAuthentication/properties/jwks':
			'用于校验令牌签名的 JSON Web 密钥集（JWKS），支持内联配置、从文件读取或远程获取。省略时，将根据签发者和提供商自动推导 JWKS URL。',
		'/$defs/LocalMcpAuthentication/properties/jwtValidationOptions':
			'在令牌签名校验通过后强制检查的声明要求。',
		'/$defs/LocalMcpAuthentication/properties/mode': '控制 MCP 请求是否必须携带有效的 JWT。',
		'/$defs/LocalMcpAuthentication/properties/provider':
			'用于推导 MCP 授权元数据及默认 JWKS URL 的身份提供商类型。',
		'/$defs/LocalMcpAuthentication/properties/resourceMetadata':
			'返回给 MCP 客户端的受保护资源元数据。',
		'/$defs/LocalMcpBackend/properties/dnsRebindingProtection':
			'按需启用的 MCP DNS 重绑定防护（要求 Host/Origin 为 localhost）。默认关闭；详见 https://github.com/agentgateway/agentgateway/issues/1855。',
		'/$defs/LocalMcpBackend/properties/failureMode':
			'当一个或多个 MCP 目标初始化失败或在扇出调用期间失败时的处理策略。默认为 `failClosed`。',
		'/$defs/LocalMcpBackend/properties/prefixMode':
			'多路复用时工具名称的命名空间规则：`always` 表示始终添加目标名称前缀，`conditional` 表示仅在需要时添加前缀。',
		'/$defs/LocalMcpBackend/properties/server':
			'多路复用多个目标时，覆盖在 `initialize`/`server/discover` 响应中向客户端报告的 MCP `serverInfo` 和网关说明。未设置的字段将回退至默认值。',
		'/$defs/LocalMcpBackend/properties/sseKeepAlive':
			'在长连接 MCP 流上发送 SSE 保活注释的时间间隔。未设置时禁用。当 agentgateway 前置了会主动回收空闲连接的负载均衡器或 API 网关时，建议配置此项。',
		'/$defs/LocalMcpBackend/properties/targets': '要进行多路复用的 MCP 服务器目标。',
		'/$defs/LocalMcpEndpoint/properties/path':
			'提供此端点服务的路径，例如 `/eng/mcp`。客户端通过 Streamable HTTP 连接。',
		'/$defs/LocalMcpEndpoint/properties/policies':
			'在顶层 `policies` 基础上，应用于此端点 MCP 请求的策略。',
		'/$defs/LocalMcpEndpoint/properties/targets': '要进行多路复用的 MCP 服务器目标。',
		'/$defs/LocalMcpTarget/oneOf/0':
			'通过 HTTP 及服务器发送事件（SSE）流式传输连接远程 MCP 服务器。',
		'/$defs/LocalMcpTarget/oneOf/0/properties/sse/anyOf/0/properties/host':
			'MCP 服务器的主机名或 URI，例如 `https://example.com` 或 `example.com:443`。',
		'/$defs/LocalMcpTarget/oneOf/0/properties/sse/anyOf/1/properties/host':
			'MCP 服务器的主机名或 IP 地址。',
		'/$defs/LocalMcpTarget/oneOf/0/properties/sse/anyOf/1/properties/path':
			'MCP 服务器上的请求路径。',
		'/$defs/LocalMcpTarget/oneOf/0/properties/sse/anyOf/1/properties/port':
			'要连接的 MCP 服务器端口。',
		'/$defs/LocalMcpTarget/oneOf/1/properties/mcp/anyOf/0/properties/host':
			'MCP 服务器的主机名或 URI，例如 `https://example.com` 或 `example.com:443`。',
		'/$defs/LocalMcpTarget/oneOf/1/properties/mcp/anyOf/1/properties/host':
			'MCP 服务器的主机名或 IP 地址。',
		'/$defs/LocalMcpTarget/oneOf/1/properties/mcp/anyOf/1/properties/path':
			'MCP 服务器上的请求路径。',
		'/$defs/LocalMcpTarget/oneOf/1/properties/mcp/anyOf/1/properties/port':
			'要连接的 MCP 服务器端口。',
		'/$defs/LocalMcpTarget/oneOf/3':
			'将 OpenAPI Schema 中的操作暴露为 MCP 工具。若 `host` 或 `path` 中指定了非根路径，将替换 Schema 中定义的服务器路径。',
		'/$defs/LocalMcpTarget/oneOf/3/properties/openapi/anyOf/0/properties/host':
			'MCP 服务器的主机名或 URI，例如 `https://example.com` 或 `example.com:443`。',
		'/$defs/LocalMcpTarget/oneOf/3/properties/openapi/anyOf/1/properties/host':
			'MCP 服务器的主机名或 IP 地址。',
		'/$defs/LocalMcpTarget/oneOf/3/properties/openapi/anyOf/1/properties/path':
			'MCP 服务器上的请求路径。',
		'/$defs/LocalMcpTarget/oneOf/3/properties/openapi/anyOf/1/properties/port':
			'要连接的 MCP 服务器端口。',
		'/$defs/LocalMcpTarget/properties/listCache':
			'针对服务器未标记为对所有用户可缓存的列表响应的缓存配置。',
		'/$defs/LocalMcpTarget/properties/name':
			'此 MCP 目标的标识名称，多路复用时用于为工具和资源名称添加前缀。',
		'/$defs/LocalMcpTarget/properties/policies':
			'用于连接此目标后端的传输策略。stdio 目标不支持此配置。MCP 策略（mcpAuthorization、mcpGuardrails）作用于完整目标集合，应配置在路由或 `mcp.policies` 上。',
		'/$defs/LocalNamedAIProvider/properties/hostOverride': '覆盖此提供商的上游主机。',
		'/$defs/LocalNamedAIProvider/properties/name':
			'此提供商的标识名称，供 `llm.models[].provider` 引用。',
		'/$defs/LocalNamedAIProvider/properties/pathOverride': '覆盖此提供商的上游路径。',
		'/$defs/LocalNamedAIProvider/properties/pathPrefix': '覆盖此提供商的默认基础路径前缀。',
		'/$defs/LocalNamedAIProvider/properties/policies': '应用于发往此提供商流量的后端策略。',
		'/$defs/LocalNamedAIProvider/properties/provider': '上游 LLM 提供商类型及其配置。',
		'/$defs/LocalNamedAIProvider/properties/tokenize':
			'是否在请求链路中执行分词。开启后可预先获知请求的部分 Token 消耗，从而实现更精准的限流，但会带来较高的计算开销。',
		'/$defs/LocalOidcConfig':
			'基于浏览器的 OIDC 身份认证策略。\n\n显式模式同样属于 OIDC，只是以手动方式提供提供商元数据，而非通过自动发现获取。未经身份认证的文档导航请求会被重定向至提供商登录流程；明确识别为非导航请求的浏览器请求则会返回 401，以便调用方自行发起文档导航。\n\n每个网关副本都会合并并发的会话刷新请求，并在 30 秒内复用刷新结果；临时性故障会缓存 1 秒。在多副本部署下，请配置提供商的刷新令牌复用宽限期（例如 Okta 的轮换宽限期），以兼容并发刷新场景；否则来自其他副本的延迟拒绝响应可能会清除刚刚轮换的新刷新 Cookie。\n\n会话刷新要求提供商在每次刷新响应中返回新的 `id_token`。若提供商未返回该字段，则在已存储的 ID 令牌过期后，用户必须重新登录。',
		'/$defs/LocalOidcConfig/properties/authorizationEndpoint': '用于启动浏览器登录流程的授权端点。',
		'/$defs/LocalOidcConfig/properties/authorizationParams':
			'附加到授权请求的额外查询参数，例如通过 `{access_type: offline, prompt: consent}` 从 Google 获取刷新令牌。网关自身设置的参数（如 `scope`、`state`、`redirect_uri`）不可被覆盖。',
		'/$defs/LocalOidcConfig/properties/clientId': '用于授权和令牌交换的 OAuth2 客户端标识符。',
		'/$defs/LocalOidcConfig/properties/clientSecret': '用于令牌交换的 OAuth2 客户端密钥。',
		'/$defs/LocalOidcConfig/properties/credentials':
			'允许用于身份认证的凭据类型。默认为 `session`；在 `ui.policies.oidc` 中默认为 `sessionOrBearer`。',
		'/$defs/LocalOidcConfig/properties/discovery':
			// biome-ignore lint/suspicious/noTemplateCurlyInString: literal OIDC discovery URL template from schema
			'可选的发现文档覆盖配置。若省略，将使用 `${issuer}/.well-known/openid-configuration` 进行发现。',
		'/$defs/LocalOidcConfig/properties/issuer': '用于自动发现及 ID 令牌校验的签发者。',
		'/$defs/LocalOidcConfig/properties/jwks': '用于校验所返回 ID 令牌的 JWKS 源。',
		'/$defs/LocalOidcConfig/properties/login':
			'可选的显式登录端点及登录前重定向配置。省略时将自动发起 OAuth 登录。',
		'/$defs/LocalOidcConfig/properties/logout':
			'可选的登出端点配置，独立于登录配置；省略时禁用登出端点。',
		'/$defs/LocalOidcConfig/properties/redirectURI':
			'由网关处理的绝对回调 URI。未经身份认证的文档导航请求将通过该登录流程重定向回来。',
		'/$defs/LocalOidcConfig/properties/scopes':
			'需要额外请求的 OAuth2 作用域（始终默认包含 `openid`）。若提供商需要该作用域才会签发刷新令牌，请添加 `offline_access`；系统会自动使用返回的刷新令牌。',
		'/$defs/LocalOidcConfig/properties/sessionTtl':
			'浏览器会话 Cookie 的有效期，默认为 7 天。实际过期时间不会超过 ID 令牌的 `exp`。',
		'/$defs/LocalOidcConfig/properties/tokenEndpoint': '用于交换授权码的令牌端点。',
		'/$defs/LocalOidcConfig/properties/tokenEndpointAuth':
			'显式提供商配置使用的令牌端点客户端身份认证方法。\n\n发现模式会自动从提供商元数据推导该值；显式模式省略此项时，默认为 `clientSecretBasic`。',
		'/$defs/LocalPolicy/properties/name': '将此策略附加到目标时使用的策略名称。',
		'/$defs/LocalPolicy/properties/phase':
			'策略的执行阶段。网关策略在路由选择前运行，路由策略在路由选择后运行。除非策略需要影响路由选择，否则默认应使用路由策略。',
		'/$defs/LocalPolicy/properties/policy': '应用于选定目标的策略配置。',
		'/$defs/LocalPolicy/properties/target': '此策略附加到的网关、监听器、路由或后端。',
		'/$defs/LocalPolicyList_ConcurrencyLimit':
			'规则列表，既可直接传入列表本身，也可由各自携带单条规则的条件条目组成。',
		'/$defs/LocalPolicyList_RateLimitSpec':
			'规则列表，既可直接传入列表本身，也可由各自携带单条规则的条件条目组成。',
		'/$defs/LocalRoute/properties/backends': '此路由用于转发流量的加权后端列表。',
		'/$defs/LocalRoute/properties/hostnames': '支持通配符',
		'/$defs/LocalRoute/properties/matches':
			'用于匹配此路由的条件（路径、方法、请求头和查询参数）。',
		'/$defs/LocalRoute/properties/name': '此路由的标识名称。',
		'/$defs/LocalRoute/properties/namespace': '限定此路由作用域的命名空间。',
		'/$defs/LocalRoute/properties/policies': '在选择后端之前应用的路由级策略。',
		'/$defs/LocalRoute/properties/ruleName': '此路由内的特定规则名称。',
		'/$defs/LocalRouteBackend/oneOf/0': '路由到顶层 `services` 列表中定义的服务。',
		'/$defs/LocalRouteBackend/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/LocalRouteBackend/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/LocalRouteBackend/oneOf/2': '要路由到的上游主机名或 IP 地址。',
		'/$defs/LocalRouteBackend/oneOf/3': '路由到进程内管理服务，而非网络上游。',
		'/$defs/LocalRouteBackend/oneOf/4/properties/dynamic/properties/target':
			'针对请求求值以计算连接目标的 CEL 表达式（例如 `extproc.workerPodIp + ":" + string(extproc.workerPodPort)`，用于读取 extProc 策略已设置的动态元数据）。求值结果必须为 `host:port` 字符串。该表达式及提供动态元数据的策略均视为受信任来源，可直接指定连接目标。未设置时，按默认行为从请求自身的 :authority/URI 读取目标。',
		'/$defs/LocalRouteBackend/properties/policies': '后端级策略，例如 TLS、身份认证和转换。',
		'/$defs/LocalRouteBackend/properties/weight': '在各后端之间进行负载均衡的相对权重。默认为 1。',
		'/$defs/LocalRouteGroup/properties/name': '此路由组的标识符，供委派路由引用。',
		'/$defs/LocalRouteGroup/properties/routes': '为便于委派和复用而组合在一起的 HTTP 路由。',
		'/$defs/LocalSimpleMcpConfig/properties/dnsRebindingProtection':
			'按需启用的 MCP DNS 重绑定防护（要求 Host/Origin 为 localhost）。默认关闭；详见 https://github.com/agentgateway/agentgateway/issues/1855。',
		'/$defs/LocalSimpleMcpConfig/properties/endpoints':
			'endpoints 用于在各自独立的路径下提供 MCP 服务器。各端点会继承顶层配置和 `policies`；端点上配置的策略会替换顶层同类型策略，但 `authorization` 和 `mcpAuthorization` 除外（二者的规则会同时生效）。顶层 `targets` 默认归属于 `/mcp` 端点（同时提供 `/sse` 服务）；如需为其单独配置设置或策略，可显式声明路径为 `/mcp` 的端点。此项需要配合 `gateways` 使用。',
		'/$defs/LocalSimpleMcpConfig/properties/failureMode':
			'当一个或多个 MCP 目标初始化失败或在扇出调用期间失败时的处理策略。默认为 `failClosed`。',
		'/$defs/LocalSimpleMcpConfig/properties/gateways':
			'gateways 将 MCP 路由挂载到命名网关，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。省略此项且存在名为 `default` 的网关时，除非已设置 port，否则 MCP 路由将自动挂载到该网关。',
		'/$defs/LocalSimpleMcpConfig/properties/policies': '应用于 MCP 请求的策略。',
		'/$defs/LocalSimpleMcpConfig/properties/port':
			'port 定义用于提供 LLM 路由服务的端口。已弃用，请改用 `gateways`。',
		'/$defs/LocalSimpleMcpConfig/properties/prefixMode':
			'多路复用时工具名称的命名空间规则：`always` 表示始终添加目标名称前缀，`conditional` 表示仅在需要时添加前缀。',
		'/$defs/LocalSimpleMcpConfig/properties/server':
			'多路复用多个目标时，覆盖在 `initialize`/`server/discover` 响应中向客户端报告的 MCP `serverInfo` 和网关说明。未设置的字段将回退至默认值。',
		'/$defs/LocalSimpleMcpConfig/properties/sseKeepAlive':
			'在长连接 MCP 流上发送 SSE 保活注释的时间间隔。未设置时禁用。当 agentgateway 前置了会主动回收空闲连接的负载均衡器或 API 网关时，建议配置此项。',
		'/$defs/LocalSimpleMcpConfig/properties/targets': '要进行多路复用的 MCP 服务器目标。',
		'/$defs/LocalSpiffeConfig/properties/additionalTrustDomains':
			'除网关自身信任域外，允许接受其入站客户端 SVID 的联邦信任域列表；本地信任域始终隐式包含在内。',
		'/$defs/LocalTCPBackendPolicies/properties/backendTLS': '连接此后端时使用的 TLS 设置。',
		'/$defs/LocalTCPBackendPolicies/properties/backendTunnel': '连接此后端时使用的隧道设置。',
		'/$defs/LocalTCPRoute/properties/backends': '此 TCP 路由将流量转发到的加权后端。',
		'/$defs/LocalTCPRoute/properties/hostnames': '支持通配符',
		'/$defs/LocalTCPRoute/properties/name': '此路由的标识名称。',
		'/$defs/LocalTCPRoute/properties/namespace': '限定此路由作用域的命名空间。',
		'/$defs/LocalTCPRoute/properties/policies': '应用于此路由流量的 TCP 级策略。',
		'/$defs/LocalTCPRoute/properties/ruleName': '此路由内的特定规则名称。',
		'/$defs/LocalTCPRouteBackend/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/LocalTCPRouteBackend/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/LocalTCPRouteBackend/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/LocalTCPRouteBackend/oneOf/1': '主机名或 IP 地址',
		'/$defs/LocalTCPRouteBackend/oneOf/2': '根据下游 TLS SNI 和原始目标端口解析连接目标。',
		'/$defs/LocalTCPRouteBackend/oneOf/2/properties/dynamic/properties/target':
			'针对 TCP 连接上下文求值以计算 `host:port` 连接目标的 CEL 表达式。可用字段包括 `source.*` 和 `destination.*`；对于 TLS 流量，`destination.hostname` 为嗅探到的 SNI。',
		'/$defs/LocalTCPRouteBackend/oneOf/3/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/LocalTCPRouteBackend/properties/policies':
			'TCP 后端的后端级策略，例如 TLS、身份认证和隧道配置。',
		'/$defs/LocalTCPRouteBackend/properties/weight':
			'在各 TCP 后端之间进行负载均衡的相对权重。默认为 1。',
		'/$defs/LocalTLSServerConfig/properties/cert':
			'TLS 证书文件路径（静态模式下为叶证书，动态 CA 模式下为 CA 证书）。\n除非设置了 `spiffe`，否则此项必填。',
		'/$defs/LocalTLSServerConfig/properties/cipherSuites': '可选的密码套件白名单（保留配置顺序）。',
		'/$defs/LocalTLSServerConfig/properties/key': 'TLS 私钥文件路径。',
		'/$defs/LocalTLSServerConfig/properties/keyExchangeGroups': '允许用于 TLS 协商的密钥交换组。',
		'/$defs/LocalTLSServerConfig/properties/maxTLSVersion':
			'支持的最高 TLS 版本（仅支持 TLS 1.2 和 1.3）。',
		'/$defs/LocalTLSServerConfig/properties/maxTlsVersion':
			'支持的最高 TLS 版本（仅支持 TLS 1.2 和 1.3）。',
		'/$defs/LocalTLSServerConfig/properties/minTLSVersion':
			'支持的最低 TLS 版本（仅支持 TLS 1.2 和 1.3）。',
		'/$defs/LocalTLSServerConfig/properties/minTlsVersion':
			'支持的最低 TLS 版本（仅支持 TLS 1.2 和 1.3）。',
		'/$defs/LocalTLSServerConfig/properties/mode':
			'证书来源模式。静态模式将 cert/key 用作叶证书；动态 CA 模式将 cert/key 用作 CA，按 SNI 按需签发叶证书。\n设置 `spiffe` 时此项不生效。',
		'/$defs/LocalTLSServerConfig/properties/root':
			'用于校验客户端证书（mTLS）的根 CA 证书文件路径。\n单向服务端 TLS 时可省略；设置 `spiffe` 时此项不生效。',
		'/$defs/LocalTLSServerConfig/properties/spiffe':
			'从 SPIFFE Workload API 获取服务端身份。\n与 `cert`/`key`/`root` 互斥，不可同时设置。',
		'/$defs/LocalTransform/properties/add': '使用 CEL 表达式计算值并追加的请求或响应头。',
		'/$defs/LocalTransform/properties/body': '用于计算替换正文的 CEL 表达式。',
		'/$defs/LocalTransform/properties/metadata': '使用 CEL 表达式计算并添加的元数据值。',
		'/$defs/LocalTransform/properties/remove': '要移除的请求或响应头名称。',
		'/$defs/LocalTransform/properties/replace':
			'用于计算完整请求或响应头集合的 CEL 表达式，会替换所有现有头部。表达式必须求值为头名称到值的映射（值为字符串；同名重复头可使用字符串列表）。伪头（`:method`、`:path` 等）会被忽略，请使用 `set`/`add` 显式设置。`replace` 会在 `add`/`set`/`remove` 之前执行，因此后续操作仍会作用于替换后的头部集合之上。',
		'/$defs/LocalTransform/properties/set': '使用 CEL 表达式计算值并设置的请求或响应头。',
		'/$defs/LocalTransformationConfig/properties/request': '在转发请求前对其进行转换。',
		'/$defs/LocalTransformationConfig/properties/response': '在返回响应前对其进行转换。',
		'/$defs/LocalUDPRoute/properties/backends': '此 UDP 路由将流量转发到的加权后端。',
		'/$defs/LocalUDPRoute/properties/name': '此路由的标识名称。',
		'/$defs/LocalUDPRoute/properties/namespace': '限定此路由作用域的命名空间。',
		'/$defs/LocalUDPRoute/properties/ruleName': '此路由内的特定规则名称。',
		'/$defs/LocalUDPRouteBackend/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/LocalUDPRouteBackend/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/LocalUDPRouteBackend/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/LocalUDPRouteBackend/oneOf/1': '主机名或 IP 地址',
		'/$defs/LocalUDPRouteBackend/oneOf/2': '根据下游 TLS SNI 和原始目标端口解析连接目标。',
		'/$defs/LocalUDPRouteBackend/oneOf/2/properties/dynamic/properties/target':
			'针对 TCP 连接上下文求值以计算 `host:port` 连接目标的 CEL 表达式。可用字段包括 `source.*` 和 `destination.*`；对于 TLS 流量，`destination.hostname` 为嗅探到的 SNI。',
		'/$defs/LocalUDPRouteBackend/oneOf/3/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/LocalUDPRouteBackend/properties/weight':
			'在各 UDP 后端之间进行负载均衡的相对权重。默认为 1。',
		'/$defs/LocalUIConfig/properties/basePath':
			'basePath 是网关前置反向代理在转发请求前剥离的路径前缀（例如 `/agentgateway`）。该前缀会自动拼接到 UI 链接、静态资源和登录重定向地址中。',
		'/$defs/LocalUIConfig/properties/gateways':
			'gateways 将 UI 及其后端路由挂载到命名网关，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。省略此项且存在名为 `default` 的网关时，UI 路由将自动挂载到该网关。',
		'/$defs/LocalUIConfig/properties/policies':
			'policies 定义 UI 及其必需 API 路由使用的路由级策略。',
		'/$defs/LocalUIPolicy/properties/apiKey': '使用 API 密钥对传入请求进行身份认证。',
		'/$defs/LocalUIPolicy/properties/authorization': '传入 HTTP 请求的授权规则。',
		'/$defs/LocalUIPolicy/properties/basicAuth':
			'使用 htpasswd 用户数据库中的 Basic Auth 凭据对传入请求进行身份认证。',
		'/$defs/LocalUIPolicy/properties/cors':
			'处理 CORS 预检请求，并为适用的请求附加所配置的 CORS 响应头。',
		'/$defs/LocalUIPolicy/properties/csrf':
			'通过对照所配置的允许来源校验请求来源，实现 CSRF 防护。',
		'/$defs/LocalUIPolicy/properties/extAuthz': '通过调用外部鉴权服务对传入请求进行授权。',
		'/$defs/LocalUIPolicy/properties/jwtAuth': '使用 JWT Bearer 令牌对传入请求进行身份认证。',
		'/$defs/LocalUIPolicy/properties/oidc': '使用 OIDC 授权码流程对浏览器请求进行身份认证。',
		'/$defs/LoggingPolicy/properties/add': '通过 CEL 表达式计算并添加的访问日志字段。',
		'/$defs/LoggingPolicy/properties/database': '数据库专用的访问日志设置。',
		'/$defs/LoggingPolicy/properties/filter': '决定是否记录请求的 CEL 表达式。',
		'/$defs/LoggingPolicy/properties/otlp': 'OTLP 日志导出设置。',
		'/$defs/LoggingPolicy/properties/preset':
			'选择标准输出（stdout）访问日志的内置字段集。未设置时，使用面向人工阅读的旧版字段集。',
		'/$defs/LoggingPolicy/properties/remove': '要移除的访问日志字段名称。',
		'/$defs/McpAuthenticationMode/oneOf/0': '必须携带由已配置签发者签发的有效令牌。这是默认选项。',
		'/$defs/McpAuthenticationMode/oneOf/1':
			'若请求携带令牌，则对其进行校验。\n警告：此模式允许未携带 JWT 令牌的请求通过！此外，网关不会返回 401 错误，因此不会触发客户端发起 OAuth 认证流程。',
		'/$defs/McpAuthenticationMode/oneOf/2':
			'从不拒绝请求。适用于在后续步骤（如授权、日志记录等）中使用令牌声明的场景。\n警告：此模式允许未携带 JWT 令牌的请求通过！此外，网关不会返回 401 错误，因此不会触发客户端发起 OAuth 认证流程。',
		'/$defs/McpAuthorization': '面向 MCP 工具、Prompt 和资源的 CEL 授权规则。',
		'/$defs/McpBackendFailureMode/oneOf/0':
			'只要任一目标初始化失败，或扇出调用期间任一上游失败，即判定整个会话失败。这是默认设置，与既有行为一致。',
		'/$defs/McpBackendFailureMode/oneOf/1':
			'跳过失败的目标或上游，继续使用健康的目标提供服务。若所有目标均失败，仍返回错误。',
		'/$defs/McpGuardrails/properties/processors':
			'应用于匹配方法的有序策略处理器列表；首个拒绝请求的处理器会短路终止后续处理链。处理器可在请求阶段、响应阶段或双阶段运行，详见 `Processor.methods`。',
		'/$defs/McpListCache':
			'针对服务器未标记为对所有用户可缓存的列表分页（`tools/list`、`prompts/list` 等）的缓存配置，包括缓存作用域为 `private`、`ttlMs: 0` 或未设置 `ttlMs` 的响应。由于大多数 SDK 默认发送 `ttlMs: 0`，因此会按未提供缓存提示处理。服务器标记为 `public` 且 `ttlMs` 为正数的分页将始终按该 TTL 缓存。',
		'/$defs/McpListCache/properties/key':
			'用于标识哪些请求可共享缓存响应的 CEL 表达式。求值得到相同字符串的请求将共享缓存条目；若表达式求值结果不是字符串，则不缓存该请求的响应。请使用 `jwt.sub` 等经验证的身份标识——使用请求头等客户端可控值会导致任意客户端读取其他用户的缓存列表。如需在所有请求间共享缓存条目，请使用 `"\'all\'"` 等常量字符串。',
		'/$defs/McpListCache/properties/ttl':
			'响应的缓存时长。当服务器返回正数 `ttlMs` 时，缓存时长不超过该上限。',
		'/$defs/McpPrefixMode': '控制如何向客户端暴露上游工具和 Prompt 名称。',
		'/$defs/McpPrefixMode/oneOf/0': '仅在存在多个目标时，使用目标名称作为名称前缀。',
		'/$defs/McpPrefixMode/oneOf/1': '即使只有一个目标，也始终为名称添加前缀。',
		'/$defs/McpPrefixMode/oneOf/2':
			'从不为名称添加前缀；存在多个目标时，通过查找提供该名称的目标来路由调用。要求名称在所有目标间保持唯一。',
		'/$defs/McpServerOverrides':
			'用于覆盖 MCP `serverInfo`（`name`/`version`/`title`）及网关说明导语的配置，仅在多路复用多个目标时生效。',
		'/$defs/McpServerOverrides/properties/instructions':
			'覆盖附加在合并后上游说明之前的网关导语。未设置时默认使用通用网关说明。',
		'/$defs/McpServerOverrides/properties/name':
			'覆盖 `serverInfo.name`。必须与 `version` 同时设置，否则会出现自定义名称与 agentgateway 自身版本号混用（或反之）的情况。未设置时默认为 `agentgateway`。',
		'/$defs/McpServerOverrides/properties/title': '覆盖 `serverInfo.title`。默认不设置。',
		'/$defs/McpServerOverrides/properties/version':
			'覆盖 `serverInfo.version`。出于相同原因，必须与 `name` 同时设置。未设置时默认为当前构建版本。',
		'/$defs/McpStatefulMode':
			'是在多个请求之间保持持久会话（Stateful），还是为每个请求单独创建会话（Stateless）。',
		'/$defs/Modalities/properties/input': '输入模态，例如 text、image、pdf、audio 或 video。',
		'/$defs/Modalities/properties/output': '输出模态，例如 text、image、audio 或 video。',
		'/$defs/Mode/oneOf/0': '要求提供来自已配置签发者的有效 JWT。',
		'/$defs/Mode/oneOf/1':
			'若请求携带 JWT，则对其进行校验。\n这是默认选项。\n警告：此模式允许未携带 JWT 的请求通过。',
		'/$defs/Mode/oneOf/2':
			'解码有效的 JWT 以供后续策略使用。\n警告：此模式允许缺少 JWT 或 JWT 无效的请求通过。',
		'/$defs/Model/properties/capabilities': '支持的功能特性。未设置的字段表示未知。',
		'/$defs/Model/properties/endpoints': '此模型支持的客户端端点；未设置时默认为对话模型。',
		'/$defs/Model/properties/limits': 'Token 限制。',
		'/$defs/Model/properties/modalities': '支持的输入与输出模态。',
		'/$defs/Model/properties/name': '便于阅读的显示名称。',
		'/$defs/Model/properties/rates': '此模型的基础定价费率。',
		'/$defs/Model/properties/reasoning': '推理能力的控制方式。',
		'/$defs/Model/properties/released': '发布日期，格式为 YYYY-MM-DD 或 YYYY-MM。',
		'/$defs/Model/properties/status':
			'生命周期阶段（alpha、beta、deprecated）；未设置时表示已正式发布（GA）。',
		'/$defs/Model/properties/tags': '此模型的自由格式能力或路由标签。',
		'/$defs/Model/properties/tiers': '在各服务层级内按上下文阈值递增排序的定价规则。',
		'/$defs/ModelCatalogSource': '模型成本目录数据来源。',
		'/$defs/ModelCatalogSource/anyOf/0/properties/file': '包含模型成本目录的磁盘文件路径。',
		'/$defs/ModelCatalogSource/anyOf/1/properties/inline': '以字符串形式内联提供的模型成本目录。',
		'/$defs/ModelCatalogSource/anyOf/2/properties/inline':
			'以结构化数据形式内联提供的模型成本目录。',
		'/$defs/ModelVisibility/oneOf/0': '公开模型可由客户端直接请求，并会出现在模型列表中。',
		'/$defs/ModelVisibility/oneOf/1': '内部模型可作为虚拟模型的路由目标，但客户端不能直接请求。',
		'/$defs/Moderation/properties/action':
			'决定是拒绝被标记的内容，还是仅进行观察。默认为 `reject`（强制执行）。',
		'/$defs/Moderation/properties/failureMode':
			'当提供商不可达或返回错误时的行为。默认为 `failClosed`。',
		'/$defs/Moderation/properties/model': '使用的内容审核模型。默认为 `omni-moderation-latest`。',
		'/$defs/Moderation/properties/policies': '调用内容审核提供商时使用的后端策略。',
		'/$defs/NetworkAuthorization': '下游网络连接的 CEL 授权规则。',
		'/$defs/OAuthGrantType/oneOf/0': 'RFC 8693 令牌交换；主体令牌作为 `subject_token` 发送。',
		'/$defs/OAuthGrantType/oneOf/1': 'RFC 7523 授权；主体令牌作为 `assertion` 发送。',
		'/$defs/OAuthTokenExchangeAuth':
			'后端引用，其 `host` URL 可包含请求路径，例如 `https://example.com/v1/route`。',
		'/$defs/OAuthTokenExchangeAuth/oneOf/0':
			'服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/OAuthTokenExchangeAuth/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/OAuthTokenExchangeAuth/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/OAuthTokenExchangeAuth/oneOf/1': '主机名或 IP 地址',
		'/$defs/OAuthTokenExchangeAuth/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/OAuthTokenExchangeAuth/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/OAuthTokenExchangeAuth/properties/actorToken':
			'RFC 8693 委托方令牌。仅用于令牌交换授权类型。',
		'/$defs/OAuthTokenExchangeAuth/properties/additionalParams':
			'附加到令牌请求的额外表单参数。参数值为针对传入请求求值的 CEL 表达式。',
		'/$defs/OAuthTokenExchangeAuth/properties/audiences':
			'用于在授权服务器上标识目标服务的 `audience` 参数。',
		'/$defs/OAuthTokenExchangeAuth/properties/authorizationLocation':
			'交换所得令牌在后端请求中的写入位置。默认放入 Authorization 请求头并添加 "Bearer " 前缀。此处不能使用 CEL `expression` 源（仅支持提取，无法写入）。',
		'/$defs/OAuthTokenExchangeAuth/properties/cache':
			'响应缓存配置。默认使用最多 8192 条的内存缓存；当令牌端点未返回 `expires_in` 时，TTL 默认为 300s。将 `maxEntries` 设为 0 可禁用缓存。',
		'/$defs/OAuthTokenExchangeAuth/properties/clientAuth':
			'调用令牌端点时使用的客户端身份认证方式。未设置时，不发送任何客户端身份认证字段。',
		'/$defs/OAuthTokenExchangeAuth/properties/grantType':
			'选择请求遵循的 RFC 规范；默认为令牌交换（RFC 8693）。',
		'/$defs/OAuthTokenExchangeAuth/properties/path': '后端上的令牌端点路径，默认为 "/"。',
		'/$defs/OAuthTokenExchangeAuth/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/OAuthTokenExchangeAuth/properties/requestedTokenType':
			'`requested_token_type` 参数。未设置时会从请求中省略（RFC 8693 将其定义为可选项）。部分提供商（例如 Auth0 自定义令牌交换）会拒绝将显式 access_token 值与自定义 `subject_token_type` 搭配使用。',
		'/$defs/OAuthTokenExchangeAuth/properties/resources': '包含目标服务 URI 的 `resource` 参数。',
		'/$defs/OAuthTokenExchangeAuth/properties/scopes': '所请求令牌的 `scope` 值，以空格分隔发送。',
		'/$defs/OAuthTokenExchangeAuth/properties/subjectToken':
			'主体令牌的读取位置及其令牌类型。默认从 Authorization Bearer 请求头读取，令牌类型为 access_token。',
		'/$defs/OidcCredentials': 'OIDC 策略接受的凭据类型。',
		'/$defs/OidcCredentials/oneOf/0': '仅接受通过该策略登录流程建立的浏览器会话。',
		'/$defs/OidcCredentials/oneOf/1':
			'接受浏览器会话，或通过 `Authorization: Bearer <token>` 传递的 JWT。此模式允许非浏览器客户端直接使用从提供商获取的令牌完成身份认证。任何由该签发者签名且 `aud` 包含此客户端的令牌（包括访问令牌）均会被接受。如需进一步收紧范围，请在 `authorization` 规则中检查声明，例如 `!has(jwt.azp) || jwt.azp == "<client-id>"`。',
		'/$defs/OidcCredentials/oneOf/2':
			'与 `sessionOrBearer` 类似，但会允许未认证的非导航请求保留原始凭据并继续传递给后续策略；浏览器导航请求则保持正常的登录重定向行为。\n\n**警告：** 请务必将此模式与 `authorization` 或其他强制鉴权策略配合使用。',
		'/$defs/OidcLogin': '可选的浏览器登录入口及未认证时的重定向目标。',
		'/$defs/OidcLogin/properties/path':
			'用于启动 OAuth 流程的本地端点，例如 `/auth/login`。将登录链接指向此处，并可按需附加 `?returnTo=/app` 以指定登录后的跳转目标。`returnTo` 必须是安全的本地路径，默认为 `/`。该端点由策略直接处理，不会转发至您的应用。',
		'/$defs/OidcLogin/properties/redirect':
			'用于重定向未经身份认证的浏览器导航请求的本地页面，例如 `/login`。此重定向发生在身份认证**之前**，既不是 OAuth 回调地址，也不是登录成功后的目标页面。网关会自动附加 `returnTo` 参数，便于您的页面在指向 `login.path` 的登录链接中保留该参数。请通过条件策略或独立路由在绕过身份认证的路由上托管此页面及其静态资源，此配置本身不会自动将其设为公开访问。Fetch 请求将收到 401 响应，并在 Location 响应头中返回此目标地址。若省略，未认证的导航请求将直接启动 OAuth 流程。',
		'/$defs/OidcLogout': '可选的本地会话登出端点及登出后重定向目标。',
		'/$defs/OidcLogout/properties/path':
			'用于清除当前策略会话 Cookie 及登录事务 Cookie 的本地端点，例如 `/auth/logout`。请从回调 URI 所在源发起 POST 请求；缺少匹配 Origin 请求头的请求将被拒绝。即使当前没有有效会话，该端点也由策略处理。此操作不会登出身份提供商，也不会吊销令牌。',
		'/$defs/OidcLogout/properties/redirect':
			'登出后 303 重定向的本地目标路径，例如 `/signed-out`。若已配置 `login.redirect` 则默认使用该路径，否则默认为 `/`。请通过路由或条件策略确保该目标路径公开可访问；若目标路径受认证保护，可能会立即利用身份提供商的现有会话再次触发 OAuth 登录。',
		'/$defs/OpenAIModeration/properties/model':
			'使用的内容审核模型。默认为 `omni-moderation-latest`。',
		'/$defs/OpenAIModeration/properties/policy': '应用于请求输入和生成输出的策略。',
		'/$defs/OpenAIModerationPolicy/properties/input': '请求输入的内容审核策略。',
		'/$defs/OpenAIModerationPolicy/properties/output': '生成输出的内容审核策略。',
		'/$defs/OpenAIProvider/properties/model': '发送给 OpenAI 的模型 ID，将覆盖客户端请求中的模型。',
		'/$defs/OpenAIProvider/properties/moderation':
			'对请求输入和生成输出执行 OpenAI 内联内容审核的配置。',
		'/$defs/OtlpExport': 'OTLP 导出的批处理与队列配置。',
		'/$defs/OtlpExport/properties/batch': '单次导出请求的批量限制。',
		'/$defs/OtlpExport/properties/concurrency': '同时在途的最大导出请求数。默认为 1。',
		'/$defs/OtlpExport/properties/queue':
			'等待导出或正在导出记录的队列上限。超出限制的记录将被丢弃。',
		'/$defs/OtlpExportBatch/properties/interval':
			'未满批次发送前，记录等待的最长时间。日志默认为 1s，链路追踪默认为 5s。',
		'/$defs/OtlpExportBatch/properties/maxBytes':
			'单次导出请求编码后的最大字节数；若单条记录超过该值，将单独发送。默认为 4 MiB。',
		'/$defs/OtlpExportBatch/properties/maxRecords': '单次导出请求包含的最大记录数。默认为 512。',
		'/$defs/OtlpExportQueue/properties/maxBytes':
			'等待导出或正在导出记录编码后的最大字节数。默认为 64 MiB。',
		'/$defs/OtlpExportQueue/properties/maxRecords':
			'等待导出或正在导出的最大记录数。默认为 65536。',
		'/$defs/OtlpLoggingConfig': '支持 `retry` 的 HTTP 外部调用后端引用。',
		'/$defs/OtlpLoggingConfig/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/OtlpLoggingConfig/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/OtlpLoggingConfig/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/OtlpLoggingConfig/oneOf/1': '主机名或 IP 地址',
		'/$defs/OtlpLoggingConfig/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/OtlpLoggingConfig/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/OtlpLoggingConfig/properties/export': '导出日志的批处理与队列配置。',
		'/$defs/OtlpLoggingConfig/properties/fields':
			'OTLP 专用的访问日志字段。未设置时沿用上级访问日志字段配置。',
		'/$defs/OtlpLoggingConfig/properties/filter': '决定是否通过 OTLP 导出请求的 CEL 表达式。',
		'/$defs/OtlpLoggingConfig/properties/path': '用于导出日志的 OTLP HTTP 路径。',
		'/$defs/OtlpLoggingConfig/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/OtlpLoggingConfig/properties/protocol': '用于导出日志的 OTLP 协议。',
		'/$defs/PathNormalization':
			'请求路径规范化规则。无论配置顺序如何，规则均按固定顺序依次执行：`DecodeUnreserved`、`RejectEscapedSlash`、`UnescapeSlash`、`MergeSlash`、`DotSegment`。只要检查百分号编码，格式错误的转义序列及 `%00` 均会被拒绝。',
		'/$defs/PathNormalization/oneOf/0': '将连续重复的斜杠合并为单个斜杠，其中 `\\` 按 `/` 处理。',
		'/$defs/PathNormalization/oneOf/1':
			'按 RFC 3986 第 5.2.4 节解析 `.` 和 `..` 路径段。`%2E` 按 `.` 处理，`\\` 按 `/` 处理，且忽略点段上的参数（`..;x`）。',
		'/$defs/PathNormalization/oneOf/2': '解码百分号编码的非保留字符（`A-Z a-z 0-9 - . _ ~`）。',
		'/$defs/PathNormalization/oneOf/3': '拒绝路径中包含 `%2F` 或 `%5C` 的请求。',
		'/$defs/PathNormalization/oneOf/4':
			'将 `%2F` 和 `%5C` 解码为 `/`。此规则与 `RejectEscapedSlash` 互斥。',
		'/$defs/PathRedirect/oneOf/0': '替换完整的请求路径。',
		'/$defs/PathRedirect/oneOf/1': '仅替换匹配到的路径前缀。',
		'/$defs/Phase/oneOf/0': '方法匹配时不运行此处理器。',
		'/$defs/Phase/oneOf/1': '在转发 MCP 请求前运行。',
		'/$defs/Phase/oneOf/2': '在获取 MCP 响应后运行。',
		'/$defs/Phase/oneOf/3': '在包含请求与响应上下文的阶段运行。',
		'/$defs/Policy/properties/defaults': '请求体默认值，仅在客户端未提供对应字段时添加。',
		'/$defs/Policy/properties/finalTransformations':
			'通过 CEL 表达式计算得到的请求体字段值，在转换为模型提供商的请求格式之后应用。',
		'/$defs/Policy/properties/modelAliases': '用于重写所请求模型名称的模型别名映射。',
		'/$defs/Policy/properties/overrides': '用于覆盖客户端所提供字段的请求体配置值。',
		'/$defs/Policy/properties/promptCaching': '面向支持缓存标记的模型提供商的提示词缓存配置。',
		'/$defs/Policy/properties/promptGuard': '应用于 LLM 流量的提示词与响应安全护栏。',
		'/$defs/Policy/properties/prompts': '添加到客户端提示词之前或之后的消息。',
		'/$defs/Policy/properties/routes': '按请求路径后缀匹配的路由类型覆盖规则。',
		'/$defs/Policy/properties/transformations': '通过 CEL 表达式计算得到的请求体字段值。',
		'/$defs/ProcessingOptions/properties/allowModeOverride':
			'是否允许外部处理服务在请求处理期间更改处理模式。',
		'/$defs/ProcessingOptions/properties/requestBodyMode': '将请求体发送给外部处理服务的方式。',
		'/$defs/ProcessingOptions/properties/requestHeaderMode': '是否将请求头发送给外部处理服务。',
		'/$defs/ProcessingOptions/properties/requestTrailerMode':
			'是否将请求尾部字段（trailers）发送给外部处理服务。',
		'/$defs/ProcessingOptions/properties/responseBodyMode': '将响应体发送给外部处理服务的方式。',
		'/$defs/ProcessingOptions/properties/responseHeaderMode': '是否将响应头发送给外部处理服务。',
		'/$defs/ProcessingOptions/properties/responseTrailerMode':
			'是否将响应尾部字段（trailers）发送给外部处理服务。',
		'/$defs/Processor/oneOf/0/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/Processor/oneOf/0/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/Processor/oneOf/0/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/Processor/oneOf/0/oneOf/1': '主机名或 IP 地址',
		'/$defs/Processor/oneOf/0/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/Processor/oneOf/0/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/Processor/oneOf/0/properties/failureMode': '处理器不可用或返回错误时的处理行为。',
		'/$defs/Processor/oneOf/0/properties/metadata':
			'针对每个请求求值并作为元数据发送至处理器的 CEL 表达式。',
		'/$defs/Processor/oneOf/0/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/Processor/oneOf/0/properties/requestHeaders': '指定需转发至策略服务器的传入请求头。',
		'/$defs/Processor/oneOf/1': '由 CEL 表达式驱动的进程内安全护栏。',
		'/$defs/Processor/oneOf/1/oneOf/0':
			'返回此消息以拒绝请求。`reject` 和 `transform` 必须且只能设置其中一项。',
		'/$defs/Processor/oneOf/1/oneOf/1':
			'返回替换后的消息体（请求阶段为 `mcp.params`，响应阶段为 `mcp.result`）。\n如需保留不想修改的字段，请使用 `merge`；返回 `null` 则保持原有消息体不变。',
		'/$defs/Processor/oneOf/1/properties/condition':
			'控制该动作是否触发的条件；未设置时表示始终触发。',
		'/$defs/Processor/properties/methods':
			'白名单：仅此处列出的方法会在所配置阶段经过此处理器。键可为精确方法名（`tools/call`）、前缀通配符（`tools/*`）、后缀通配符（`*/list`），或用于匹配所有方法的 `*`。未匹配任何键的方法会跳过此处理器；匹配优先级详见 [`phase::resolve`]。',
		'/$defs/PromptCachingConfig/properties/cacheMessageOffset':
			'选择缓存标记放置位置时使用的消息偏移量。',
		'/$defs/PromptCachingConfig/properties/cacheMessages':
			'当提供商支持时，为对话消息添加缓存标记。',
		'/$defs/PromptCachingConfig/properties/cacheSystem':
			'当提供商支持时，为系统提示词添加缓存标记。',
		'/$defs/PromptCachingConfig/properties/cacheTools': '当提供商支持时，为工具定义添加缓存标记。',
		'/$defs/PromptCachingConfig/properties/minTokens': '添加缓存标记前所需的最小提示词长度。',
		'/$defs/PromptEnrichment/properties/append': '追加到每个对话请求末尾的消息。',
		'/$defs/PromptEnrichment/properties/prepend': '添加到每个对话请求开头的消息。',
		'/$defs/PromptGuard/properties/request': '在客户端请求发往 LLM 之前应用的护栏。',
		'/$defs/PromptGuard/properties/response': '在 LLM 响应返回给客户端之前应用的护栏。',
		'/$defs/PromptGuard/properties/streaming': '对流式响应和实时 WebSocket 消息应用提示词护栏。',
		'/$defs/PromptGuardStreamingMode/oneOf/0': '不对流式响应或实时 WebSocket 消息应用提示词护栏。',
		'/$defs/PromptGuardStreamingMode/oneOf/1': '对流式响应和实时 WebSocket 消息应用提示词护栏。',
		'/$defs/Provider/properties/models': '模型 ID 到其定价费率及阶梯定价的映射。',
		'/$defs/ProviderConfig/properties/audiences':
			'允许的令牌受众。非空列表要求 JWT 包含匹配的 `aud` 声明。',
		'/$defs/ProviderConfig/properties/issuer':
			'预期的令牌签发者。JWT 的 `iss` 声明为必填项且必须匹配。',
		'/$defs/ProviderConfig/properties/jwks':
			'用于校验令牌签名的 JSON Web 密钥集（JWKS），支持内联配置、从文件读取或远程获取。',
		'/$defs/ProviderConfig/properties/jwtValidationOptions':
			'在令牌签名校验通过后强制检查的声明要求。',
		'/$defs/ProviderFormat':
			'自定义提供商声明的上游传输格式。\n\n与 `InputFormat` 不同，此项描述的是后端接受的格式，而非客户端发送的格式。与 `RouteType` 不同，它仅适用于可转换或透传的 LLM 负载端点；models 和 passthrough 等通用路由没有 `ProviderFormat`。',
		'/$defs/ProviderFormatConfig/properties/path': '此特定上游格式的可选路径覆盖。',
		'/$defs/ProviderFormatConfig/properties/type': '该自定义提供商声明接受的上游 API 格式。',
		'/$defs/ProviderPreset':
			'由 agentgateway 维护的命名自定义提供商配置。\n\n这些预设与 `Provider` 并列定义：独立配置和 xDS 配置均在此处展开，从而保持一致的端点与格式行为。',
		'/$defs/Proxy/properties/mode': '下游连接是否必须包含 PROXY 协议头。',
		'/$defs/Proxy/properties/version': '允许下游客户端使用的 PROXY 协议版本。',
		'/$defs/ProxyMode/oneOf/0': '要求每个连接都必须包含 PROXY 协议头。',
		'/$defs/ProxyMode/oneOf/1': '同时接受包含和不包含 PROXY 协议头的连接。',
		'/$defs/ProxyVersion/oneOf/0': '接受 PROXY 协议 v1。',
		'/$defs/ProxyVersion/oneOf/1': '接受 PROXY 协议 v2。',
		'/$defs/ProxyVersion/oneOf/2': '接受 PROXY 协议 v1 或 v2。',
		'/$defs/QueryMatch/properties/name': '要匹配的查询参数名称。',
		'/$defs/QueryMatch/properties/value': '查询参数值必须匹配的精确值或正则表达式。',
		'/$defs/RateLimitSpec/properties/fillInterval': '本地令牌桶的补充间隔。',
		'/$defs/RateLimitSpec/properties/key':
			'用于选择令牌桶的 CEL 表达式，例如按用户限流可使用 `jwt.sub`，按团队限流可使用 `jwt.team`。每个不同的值都会分配独立的令牌桶并应用上述限制；未携带键或键无法求值的请求共用同一个令牌桶。令牌桶仅在单个代理实例本地生效，每条规则保留的令牌桶数量有上限，超出时会淘汰最少使用的令牌桶。',
		'/$defs/RateLimitSpec/properties/maxTokens': '本地令牌桶可累积的最大令牌数。',
		'/$defs/RateLimitSpec/properties/tokensPerFill': '每个补充间隔向本地令牌桶补充的令牌数。',
		'/$defs/RateLimitSpec/properties/type': '指定此限流规则按请求数还是按 LLM Token 用量计数。',
		'/$defs/RateLimitType/oneOf/0': '将每个请求计为 1 个单位。',
		'/$defs/RateLimitType/oneOf/1': '统计 LLM Token 用量。',
		'/$defs/Rates/properties/cacheRead': '每百万缓存读取 Token 的费用。',
		'/$defs/Rates/properties/cacheWrite': '每百万缓存写入 Token 的费用。',
		'/$defs/Rates/properties/cacheWriteDetails':
			'每百万缓存写入 Token 的费用，按非默认 TTL（`1h`、`12h`）作为键。未设置的 TTL 回退至 cacheWrite。',
		'/$defs/Rates/properties/input': '每百万输入（提示词）Token 的费用。',
		'/$defs/Rates/properties/inputAudio': '每百万输入音频 Token 的费用。未设置时回退至输入费率。',
		'/$defs/Rates/properties/output': '每百万输出（补全）Token 的费用。',
		'/$defs/Rates/properties/outputAudio': '每百万输出音频 Token 的费用。未设置时回退至输出费率。',
		'/$defs/Rates/properties/perAudioMinute':
			'按时长计费的模型（如 `whisper-1`）的每分钟输入音频费用。',
		'/$defs/Rates/properties/perPage': '文档或 OCR 模型的每页费用。',
		'/$defs/Rates/properties/reasoning': '每百万推理 Token 的费用。未设置时回退至输出费率。',
		'/$defs/RawConfig/properties/additionalTrustDomains':
			'入站 HBONE 连接接受的额外 SPIFFE 信任域列表（以逗号分隔）。本地 trust_domain 始终隐式包含在内。',
		'/$defs/RawConfig/properties/adminAddr':
			'管理 UI 地址，格式为 "ip:port"、"localhost:port"、"unix:/path/to/socket" 或 "off"。',
		'/$defs/RawConfig/properties/backend': '上游连接配置，包括保活、超时和连接池设置。',
		'/$defs/RawConfig/properties/caAddress': '用于签发 SPIFFE 证书的证书颁发机构（CA）地址。',
		'/$defs/RawConfig/properties/caAuthToken': '与证书颁发机构通信时使用的身份认证令牌。',
		'/$defs/RawConfig/properties/callouts':
			'网关代为发起的外部调用（外呼）配置，包括云提供商凭据拉取、JWKS 获取、OIDC 发现及外部鉴权等。',
		'/$defs/RawConfig/properties/clusterId': '此网关所在集群的标识符。默认为 "Kubernetes"。',
		'/$defs/RawConfig/properties/connectionMinTerminationDeadline':
			'允许连接优雅终止的最短时间。默认为 0。',
		'/$defs/RawConfig/properties/connectionTerminationDeadline':
			'服务关闭期间等待连接优雅关闭的最长时间。',
		'/$defs/RawConfig/properties/customFunctions':
			'可供所有 CEL 表达式调用的自定义 CEL 函数，用于定义可在任意表达式中复用的逻辑片段。\n请将一个或多个函数定义配置为多行块字符串，例如：\n`customFunctions: |`\n`  isInternal() { request.headers["x-env"] == "internal" }`\n`  this.joined(prefix, parts...) { prefix + this + parts.join("") }`',
		'/$defs/RawConfig/properties/database':
			'本地运行时功能使用的主数据库。除非 `config.logging.database` 单独设置了 `url` 或配置了 `enabled: false`，否则请求日志也会存储于此。',
		'/$defs/RawConfig/properties/dns': 'DNS 解析器设置。',
		'/$defs/RawConfig/properties/eccCurve':
			'生成密钥所使用的椭圆曲线，适用于证书颁发机构 CSR 与动态 CA 叶证书。默认为 P384。',
		'/$defs/RawConfig/properties/enableIpv6': '启用 IPv6 地址解析与绑定。默认为 true。',
		'/$defs/RawConfig/properties/fileAccess':
			'限制配置 API 校验与 xDS 后端 TLS 允许访问的资源文件范围。\n按最长前缀匹配生效；若长度相同，则 `deny` 优先。',
		'/$defs/RawConfig/properties/gateway': '此网关的名称。配置 xDS 时必填。',
		'/$defs/RawConfig/properties/hbone': 'HBONE（HTTP/2 CONNECT 隧道）协议配置。',
		'/$defs/RawConfig/properties/histograms':
			'要采集的直方图表示形式。原生直方图仅通过 Prometheus protobuf 格式暴露。默认为 classic。',
		'/$defs/RawConfig/properties/localXdsPath': '本地 XDS 路径。未指定时将使用当前配置文件。',
		'/$defs/RawConfig/properties/logging':
			'日志配置，包括过滤条件、日志级别、输出格式和自定义字段。',
		'/$defs/RawConfig/properties/mcp': 'MCP 网关设置。',
		'/$defs/RawConfig/properties/metrics': '指标配置，包括排除指标和自定义字段。',
		'/$defs/RawConfig/properties/modelCatalog':
			'模型成本目录来源；各条目按顺序合并，靠后的条目优先级更高。',
		'/$defs/RawConfig/properties/namespace': '此网关实例所在的 Kubernetes 命名空间。',
		'/$defs/RawConfig/properties/network': '此网关所属的网络名称，用于地域感知路由。',
		'/$defs/RawConfig/properties/readinessAddr':
			'就绪探针服务器地址，格式为 "ip:port"、"localhost:port"、"unix:/path/to/socket" 或 "off"。',
		'/$defs/RawConfig/properties/sensitiveHeaders':
			'需在链路追踪和调试输出中对其值进行脱敏的额外请求头。',
		'/$defs/RawConfig/properties/serviceAccount':
			'此网关使用的 Kubernetes 服务账号，用于构造其 SPIFFE 身份。',
		'/$defs/RawConfig/properties/session': '有状态会话管理配置。',
		'/$defs/RawConfig/properties/skipValidateTrustDomain':
			'设为 true 时，跳过入站 HBONE 连接的 SPIFFE 信任域校验。',
		'/$defs/RawConfig/properties/spiffe':
			'本地 SPIFFE Workload API 配置。\n设置后，监听器和后端可从 SPIFFE 获取 TLS 身份。',
		'/$defs/RawConfig/properties/standardAttributes':
			'为基于数据库的本地运行时功能填充的标准请求日志属性。',
		'/$defs/RawConfig/properties/statsAddr':
			'统计与指标服务器地址，格式为 "ip:port"、"localhost:port"、"unix:/path/to/socket" 或 "off"。',
		'/$defs/RawConfig/properties/storage':
			'控制 UI 管理的配置是写入配置文件，还是写入数据库覆盖层。',
		'/$defs/RawConfig/properties/tracing': '分布式链路追踪配置。',
		'/$defs/RawConfig/properties/trustDomain': '此网关的 SPIFFE 信任域。',
		'/$defs/RawConfig/properties/workerThreads':
			'异步运行时的工作线程数。支持传入数字或 "auto" 等字符串。',
		'/$defs/RawConfig/properties/xdsAddress': '用于动态配置的 xDS 控制平面地址。',
		'/$defs/RawConfig/properties/xdsAuthToken': '与 xDS 控制平面通信时使用的身份认证令牌。',
		'/$defs/RawDefaultClientSecretBasicAuth/properties/clientId':
			'用于在授权服务器上标识网关的 `client_id` 参数。',
		'/$defs/RawDefaultClientSecretBasicAuth/properties/clientSecret':
			'通过 HTTP Basic 身份认证发送给授权服务器的 OAuth 2.0 客户端密钥。',
		'/$defs/RawDnsConfig/properties/edns0':
			'是否在解析器中启用 EDNS0（DNS 扩展机制）。\n设为 `None` 时保留系统解析器的默认设置。\n也可通过 `DNS_EDNS0` 环境变量进行配置。',
		'/$defs/RawDnsConfig/properties/lookupFamily':
			'控制 DNS 解析器为上游连接查询的 IP 地址族。\n可选值：All、Auto、V4Preferred、V4Only、V6Only。\n默认为 Auto（enableIpv6 为 false 时仅查询 IPv4，为 true 时同时查询 IPv4 和 IPv6）。',
		'/$defs/RawDnsConfig/properties/maxTtl':
			'无论 DNS 服务器返回的 TTL 为多少，两次 DNS 刷新之间的最大间隔时间。\n适用于上游 IP 变更频率高于其通告 TTL 的场景。设为 0 可禁用缓存。',
		'/$defs/RawHBONE/properties/connectionWindowSize':
			'HTTP/2 连接级流量控制窗口大小（单位：字节）。默认为 16 MiB。',
		'/$defs/RawHBONE/properties/frameSize': 'HTTP/2 最大帧大小（单位：字节）。默认为 1 MiB。',
		'/$defs/RawHBONE/properties/poolMaxStreamsPerConn':
			'连接池中单个连接允许的最大并发流数。默认为 100。',
		'/$defs/RawHBONE/properties/poolUnusedReleaseTimeout':
			'连接池中未使用的连接在被释放前的等待时长。',
		'/$defs/RawHBONE/properties/windowSize':
			'HTTP/2 单流流量控制窗口大小（单位：字节）。默认为 4 MiB。',
		'/$defs/RawLogging/properties/database':
			'请求日志数据库。省略（或设为 null）且已配置 `config.database` 时，请求日志将存储在 `config.database` 中。设为 `enabled: false` 可关闭请求日志存储。',
		'/$defs/RawLogging/properties/fields': '要在日志条目中添加或移除的自定义字段。',
		'/$defs/RawLogging/properties/filter': '用于筛选需要记录日志的请求的 CEL 表达式。',
		'/$defs/RawLogging/properties/format': '日志输出格式：`text` 或 `json`。',
		'/$defs/RawLogging/properties/level':
			'日志级别：可为单个级别（如 `info`）、以逗号分隔的按模块级别字符串（如 `info,agent_core=trace`），或按模块级别列表（如 `[info, agent_core=trace]`）。',
		'/$defs/RawLoggingDatabase':
			'请求日志数据库。未指定 `url` 时，请求日志将存储在 `config.database` 中。',
		'/$defs/RawLoggingDatabase/properties/enabled':
			'是否将请求日志存储至数据库。省略时，只要设置了 `url` 或 `config.database.url` 即启用存储，否则不存储；设为 true 时两者至少需设置其一；设为 false 时，即使配置了 `config.database` 也不会启动请求日志存储。',
		'/$defs/RawLoggingDatabase/properties/maxConnections':
			'此数据库连接池允许打开的最大连接数，默认为 5。\n仅可与 `url` 同时设置。未设置 `url` 时，直接复用 `config.database` 的连接池及其上限；设置了 `url` 时，仅当 `url` 与 `maxConnections` 均与 `config.database` 一致时才共享连接池。',
		'/$defs/RawLoggingDatabase/properties/url':
			'请求日志数据库的连接 URL。以 postgres:// 或 postgresql:// 开头的 URL 将使用 Postgres；其他值均视为 SQLite 数据库。\n默认使用 `config.database`。',
		'/$defs/RawLoggingFields/properties/add':
			'字段名称到 CEL 表达式的映射，用于计算要添加到日志中的值。',
		'/$defs/RawLoggingFields/properties/remove': '要从日志条目中移除的字段名称。',
		'/$defs/RawMcpConfig/properties/sessionTtl':
			'MCP 会话自动关闭前的生存时间（TTL）。默认为 30 分钟。',
		'/$defs/RawMetricFields/properties/add':
			'字段名称到 CEL 表达式的映射，用于计算要添加到指标中的值。',
		'/$defs/RawMetrics/properties/fields':
			'添加到所有指标的自定义字段。字段取值基数不受限制，每个不同的取值都会创建一个新的时间序列。',
		'/$defs/RawMetrics/properties/remove': '要排除采集的指标名称。',
		'/$defs/RawOAuthClientAuth/oneOf/0':
			'通过 HTTP Basic Authorization 请求头发送 `client_id`/`client_secret`（RFC 6749 §2.3.1）。',
		'/$defs/RawOAuthClientAuth/oneOf/0/properties/clientId':
			'用于在授权服务器上标识网关的 `client_id` 参数。',
		'/$defs/RawOAuthClientAuth/oneOf/1': '在请求表单正文中发送 `client_id`/`client_secret`。',
		'/$defs/RawOAuthClientAuth/oneOf/1/properties/clientId':
			'用于在授权服务器上标识网关的 `client_id` 参数。',
		'/$defs/RawOAuthClientAuth/oneOf/2': '`privateKeyJwt` 客户端断言（RFC 7523）。',
		'/$defs/RawOAuthClientAuth/oneOf/2/properties/certificate':
			'PEM 编码的 X.509 证书链，叶证书位于最前。叶证书公钥必须与 `signing_key` 匹配，令牌端点才能校验断言。若不匹配或比对失败，将记录日志但不会阻止配置加载。',
		'/$defs/RawOAuthClientAuth/oneOf/2/properties/certificateHeader':
			'根据 `certificate` 生成的 JWS 证书头部字段。配置 `certificate` 时必填。',
		'/$defs/RawOAuthClientAuth/oneOf/2/properties/clientId':
			'用于在授权服务器上标识网关的 `client_id` 参数。',
		'/$defs/RawOAuthClientAuth/oneOf/2/properties/signingKey':
			'PEM 编码的签名私钥（RSA 或 EC，需与 `alg` 匹配）。',
		'/$defs/RawSession/properties/key':
			'用于保护会话令牌的 AES-256-GCM 会话保护密钥。\n未设置时，若配置文件或数据库可写，将自动生成密钥。\n设为 `disabled` 可保持会话不加密。\n例如，可通过 `openssl rand -hex 32` 生成。',
		'/$defs/RawSpiffeConfig/properties/endpoint':
			'SPIFFE Workload API 端点（例如 `unix:///run/spire/agent.sock`）。',
		'/$defs/RawStandardAttributes/properties/group':
			'用于填充 `agentgateway.group` 请求日志属性的 CEL 表达式。',
		'/$defs/RawStandardAttributes/properties/session':
			'用于标识请求所属会话的 CEL 表达式，在 CEL 中暴露为 `request.agent.session`。\n若未设置或表达式求值失败，将从常见代理请求头（如 `x-claude-code-session-id`）自动识别会话。返回 `null` 表示该请求不属于任何会话。',
		'/$defs/RawStandardAttributes/properties/user':
			'用于填充 `agentgateway.user` 请求日志属性的 CEL 表达式。',
		'/$defs/RawTracing/properties/clientSampling':
			"用于确定客户端采样比例的表达式。\n若传入请求已包含追踪上下文，客户端采样将决定是否创建新的追踪跨度。\n表达式求值结果应为 0.0 至 1.0（0% 至 100%）之间的浮点数，或布尔值 true/false。\n默认为 'true'。",
		'/$defs/RawTracing/properties/fields': '要在追踪跨度中添加或移除的自定义字段。',
		'/$defs/RawTracing/properties/headers':
			'导出 OTLP 链路追踪数据时附带的 HTTP 请求头，例如身份认证请求头。',
		'/$defs/RawTracing/properties/otlpEndpoint': '用于导出链路追踪数据的 OTLP 收集器端点 URL。',
		'/$defs/RawTracing/properties/otlpProtocol': 'OTLP 传输协议：`grpc` 或 `http`。',
		'/$defs/RawTracing/properties/path': 'OTLP 路径。默认为 /v1/traces。',
		'/$defs/RawTracing/properties/randomSampling':
			"用于确定随机采样比例的表达式。\n若传入请求尚未包含追踪上下文，随机采样将决定是否创建新的追踪跨度。\n表达式求值结果应为 0.0 至 1.0（0% 至 100%）之间的浮点数，或布尔值 true/false。\n默认为 'false'。",
		'/$defs/Reasoning/properties/budgetTokens': '支持的推理 Token 预算范围。',
		'/$defs/Reasoning/properties/effort': '支持的推理强度（effort）级别。',
		'/$defs/Reasoning/properties/toggle': '是否支持开启或关闭推理模式。',
		'/$defs/RegexRule/anyOf/0': '使用内置敏感数据模式。',
		'/$defs/RegexRule/anyOf/0/properties/builtin': '内置模式名称。',
		'/$defs/RegexRule/anyOf/1': '使用自定义正则表达式。',
		'/$defs/RegexRule/anyOf/1/properties/pattern': '需要评估的正则表达式模式。',
		'/$defs/RegexRules/properties/action': '正则表达式规则命中时采取的操作。',
		'/$defs/RegexRules/properties/rules': '需要评估的正则表达式或内置模式。',
		'/$defs/RejectAuditAction':
			'适用于不支持脱敏（仅支持拒绝或观察）的护栏操作。Bedrock、Webhook、OpenAI moderation、Google Model Armor 和 Azure Content Safety 自行决定需要标记哪些内容，网关仅负责决定是执行该判定还是仅记录日志。',
		'/$defs/RejectAuditAction/oneOf/0':
			'执行护栏的原生判定结果（拦截，或在 Bedrock 场景下执行匿名化）。这是默认选项，保留原有的强制执行行为。',
		'/$defs/RejectAuditAction/oneOf/1':
			'观察模式：调用护栏并记录其判定结果（指标与结构化日志），但绝不拦截或脱敏——内容始终原样放行。',
		'/$defs/RemoteRateLimit/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/RemoteRateLimit/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/RemoteRateLimit/oneOf/0/properties/service/properties/port': '要路由至目标服务的端口。',
		'/$defs/RemoteRateLimit/oneOf/1': '主机名或 IP 地址',
		'/$defs/RemoteRateLimit/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/RemoteRateLimit/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/RemoteRateLimit/properties/descriptors': '发送到远程限流服务的描述符列表。',
		'/$defs/RemoteRateLimit/properties/domain': '发送到远程限流服务的限流域。',
		'/$defs/RemoteRateLimit/properties/failureMode':
			'当远程限流服务不可用或返回错误时的行为。默认为 failClosed，即服务故障时拒绝请求并返回 500 状态码。',
		'/$defs/RemoteRateLimit/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/RemoteRateLimitFailureMode':
			'定义远程限流服务不可用或返回错误时代理的行为。\n\n默认为 `FailClosed`。在失败时拒绝模式下，服务不可用时将返回 500 Internal Server Error；在失败时放行模式下，即使服务故障也会放行请求。\n\n# 配置说明\n\n配置文件同时支持驼峰命名（`failOpen`、`failClosed`）和帕斯卡命名（`FailOpen`、`FailClosed`）。',
		'/$defs/RemoteRateLimitFailureMode/oneOf/0':
			'当限流服务不可用时拒绝请求并返回 500 状态码（默认）。',
		'/$defs/RemoteRateLimitFailureMode/oneOf/1':
			'当限流服务不可用时拒绝请求并返回 500 状态码（默认）。',
		'/$defs/RemoteRateLimitFailureMode/oneOf/2': '当限流服务不可用时放行请求。',
		'/$defs/RemoteRateLimitFailureMode/oneOf/3': '当限流服务不可用时放行请求。',
		'/$defs/RequestDecompression/properties/algorithms':
			'用于解码请求体的压缩算法。使用其他编码或多重编码的请求体会原样转发。默认为 gzip。',
		'/$defs/RequestGuard/oneOf/0': '应用基于正则表达式的脱敏或拒绝规则。',
		'/$defs/RequestGuard/oneOf/1': '调用 Webhook 评估提示词。',
		'/$defs/RequestGuard/oneOf/2': '使用 OpenAI 内容审核评估提示词。',
		'/$defs/RequestGuard/oneOf/3': '使用 AWS Bedrock Guardrails 评估提示词。',
		'/$defs/RequestGuard/oneOf/4': '使用 Google Model Armor 评估提示词。',
		'/$defs/RequestGuard/oneOf/5': '使用 Azure Content Safety 评估提示词。',
		'/$defs/RequestGuard/properties/rejection': '请求被拒绝时返回的响应。',
		'/$defs/RequestGuard/properties/scope': '此护栏要检查的请求内容范围。',
		'/$defs/RequestMirror/properties/backend': '接收镜像请求副本的后端。',
		'/$defs/RequestMirror/properties/percentage': '要镜像的匹配请求比例，取值范围为 0.0 到 1.0。',
		'/$defs/RequestParking': '限制 Actor 等待容量恢复期间通过请求排队缓冲保持的请求。',
		'/$defs/RequestParking/properties/budget': '等待 Actor 变为可路由状态的最长时间。',
		'/$defs/RequestParking/properties/max':
			'等待 Actor 恢复的最大并发请求数。设为 0 可禁用请求排队缓冲。',
		'/$defs/RequestParking/properties/retryFactor':
			'请求排队缓冲期间每次重试后应用于间隔时间的退避倍数。',
		'/$defs/RequestParking/properties/retryInterval':
			'请求排队缓冲期间重试 ResumeActor 的初始间隔。',
		'/$defs/RequestRedirect/properties/authority': '应用于重定向 URL 的主机或端口重写规则。',
		'/$defs/RequestRedirect/properties/path': '应用于重定向 URL 的路径重写规则。',
		'/$defs/RequestRedirect/properties/scheme':
			'重定向 URL 中使用的协议方案，例如 `http` 或 `https`。',
		'/$defs/RequestRedirect/properties/status': '重定向时返回的 HTTP 状态码。',
		'/$defs/RequestRejection/properties/body': '内容被拒绝时返回的响应体。',
		'/$defs/RequestRejection/properties/headers': '在拒绝响应中需要添加、设置或移除的响应头。',
		'/$defs/RequestRejection/properties/status': '内容被拒绝时返回的 HTTP 状态码。',
		'/$defs/ResourceName/properties/name': '标识此资源的名称。',
		'/$defs/ResourceName/properties/namespace':
			'限定此资源作用域的命名空间，用于完整的 `namespace/name` 引用格式。',
		'/$defs/ResponseCompression/properties/algorithms':
			'可与客户端 Accept-Encoding 请求头协商的压缩算法。当客户端对多个算法的偏好权重相同时，优先选用列表中排在最前的算法。默认为 gzip。',
		'/$defs/ResponseGuard/oneOf/0': '应用基于正则表达式的脱敏或拒绝规则。',
		'/$defs/ResponseGuard/oneOf/1': '调用 Webhook 评估响应。',
		'/$defs/ResponseGuard/oneOf/2': '使用 AWS Bedrock Guardrails 评估响应。',
		'/$defs/ResponseGuard/oneOf/3': '使用 Google Model Armor 评估响应。',
		'/$defs/ResponseGuard/oneOf/4': '使用 Azure Content Safety 评估响应。',
		'/$defs/ResponseGuard/properties/rejection': 'LLM 响应被拒绝时返回的响应。',
		'/$defs/ResponseGuard/properties/scope': '此护栏要检查的响应内容范围。',
		'/$defs/RetryPolicy/properties/attempts': '原始请求之后的最大重试次数。设为 `0` 可禁用重试。',
		'/$defs/RetryPolicy/properties/backoff': '重试之间的延迟时间。',
		'/$defs/RetryPolicy/properties/codes': '需要触发重试的 HTTP 响应状态码。默认为空。',
		'/$defs/RetryPolicy/properties/condition':
			'针对每次响应求值的 CEL 表达式，用于决定是否重试。当响应状态码命中 `codes`，**或**该表达式求值为 `true` 时触发重试。',
		'/$defs/RetryPolicy/properties/precondition':
			'在发起任何请求前针对当前请求求值的 CEL 表达式；结果为 `false` 时禁用重试（仅执行首次请求），例如 `request.method == "GET"`。\n由于重试需要在内存中缓冲请求体以便重放，当已知请求不可重试（如流式请求或 WebSocket）时，可通过此项避免相应开销。',
		'/$defs/RetryableBackend': '支持 `retry` 的 HTTP 外部调用后端引用。',
		'/$defs/RetryableBackend/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/RetryableBackend/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/RetryableBackend/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/RetryableBackend/oneOf/1': '主机名或 IP 地址',
		'/$defs/RetryableBackend/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/RetryableBackend/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/RetryableBackend/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/RouteMatch/properties/headers': '应用此路由时必须匹配的 HTTP 请求头。',
		'/$defs/RouteMatch/properties/method': '应用此路由时必须匹配的 HTTP 方法。',
		'/$defs/RouteMatch/properties/path':
			'路径匹配规则（精确、前缀或正则表达式）。默认为 "/" 前缀匹配。',
		'/$defs/RouteMatch/properties/query': '应用此路由时必须匹配的查询参数。',
		'/$defs/RouteName/properties/kind': '策略目标引用中使用的资源类型。',
		'/$defs/RouteName/properties/name': '此路由的标识名称。',
		'/$defs/RouteName/properties/namespace':
			'限定此路由作用域的命名空间，用于完整的 `namespace/name` 引用格式。',
		'/$defs/RouteName/properties/ruleName': '路由内的特定规则，用于定向策略引用。',
		'/$defs/RouteType':
			'HTTP 端点类型，例如 `/v1/chat/completions` 或 `/v1/messages`。\n\n该类型同时用于匹配的客户端路由与最终发往上游的路由。在对话场景下两者可能不同：例如客户端发起的 Anthropic `/v1/messages` 请求属于 `RouteType::Messages` 和 `InputFormat::Messages`，但经转换后可能以 `RouteType::Completions` 发往上游。\n\n`RouteType` 描述的是 HTTP 端点类型，`InputFormat` 描述的是解析后的客户端负载及需返回给客户端的响应结构。两者的主要区别在于 `RouteType` 还包含 Detect 和 Passthrough 等模式。',
		'/$defs/RouteType/oneOf/0': 'OpenAI /v1/chat/completions',
		'/$defs/RouteType/oneOf/1': 'Anthropic /v1/messages',
		'/$defs/RouteType/oneOf/10': 'Gemini models/{model}:countTokens',
		'/$defs/RouteType/oneOf/11': 'Cohere /v2/rerank（文档重排）',
		'/$defs/RouteType/oneOf/12': 'OpenAI /v1/decisions',
		'/$defs/RouteType/oneOf/13': 'TypeSafe /v1/systemone',
		'/$defs/RouteType/oneOf/2': 'OpenAI /v1/models',
		'/$defs/RouteType/oneOf/3': '将请求原样发送到上游 LLM 提供商',
		'/$defs/RouteType/oneOf/4':
			'将请求原样发送到上游 LLM 提供商，同时尝试从中提取信息并应用部分策略（限流与遥测；不包含安全护栏）。',
		'/$defs/RouteType/oneOf/5': 'OpenAI /responses',
		'/$defs/RouteType/oneOf/6': 'OpenAI /embeddings',
		'/$defs/RouteType/oneOf/7': 'OpenAI /realtime（WebSocket）',
		'/$defs/RouteType/oneOf/8': 'Anthropic /v1/messages/count_tokens',
		'/$defs/RouteType/oneOf/9':
			'Gemini models/{model}:generateContent 与 models/{model}:streamGenerateContent',
		'/$defs/RuleSerde/anyOf/0/oneOf/0': '当此 CEL 表达式求值结果为 true 时允许请求。',
		'/$defs/RuleSerde/anyOf/0/oneOf/1':
			'当此 CEL 表达式求值结果为 true 时拒绝请求。不建议使用此模式，因为表达式求值失败时无法拒绝请求；建议优先使用 `Allow` 或 `Require`。如确需使用，请针对求值错误采取防御性设计。',
		'/$defs/RuleSerde/anyOf/0/oneOf/2': '要求此 CEL 表达式求值结果为 true。',
		'/$defs/RuleSet/properties/rules': '针对请求进行求值的 CEL 授权规则。',
		'/$defs/SessionAffinityPolicy':
			'基于现有请求属性配置尽力而为的会话亲和性。\n\nsource CEL 表达式用于提取亲和键值，具有相同值的请求会稳定地负载均衡到同一健康服务端点或 AI 提供商。与会话保持不同，该策略不会标识或追踪先前选定的后端，因此在可用后端发生变化时可能会重新映射。',
		'/$defs/SessionAffinityPolicy/properties/source':
			'针对请求状态求值的 CEL 表达式，必须返回字符串或字节值。示例：`request.headers["x-session-id"]` 或 `string(source.address)`。',
		'/$defs/SimpleBackendReferenceWithPolicies/oneOf/0':
			'服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/SimpleBackendReferenceWithPolicies/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/SimpleBackendReferenceWithPolicies/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/SimpleBackendReferenceWithPolicies/oneOf/1': '主机名或 IP 地址',
		'/$defs/SimpleBackendReferenceWithPolicies/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/SimpleBackendReferenceWithPolicies/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/SimpleBackendReferenceWithPolicies/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/SimpleChatCompletionMessage': 'SimpleChatCompletionMessage 表示简化的对话消息',
		'/$defs/SimpleChatCompletionMessage/properties/content': '消息文本内容。',
		'/$defs/SimpleChatCompletionMessage/properties/role':
			'消息角色，例如 "system"、"user" 或 "assistant"。',
		'/$defs/SimpleLocalBackendPolicies/properties/backendAuth': '发送至此后端的身份认证凭据。',
		'/$defs/SimpleLocalBackendPolicies/properties/backendTLS': '连接此后端时使用的 TLS 设置。',
		'/$defs/SimpleLocalBackendPolicies/properties/backendTunnel': '连接此后端时使用的隧道设置。',
		'/$defs/SimpleLocalBackendPolicies/properties/http': '此后端的 HTTP 协议设置。',
		'/$defs/SimpleLocalBackendPolicies/properties/requestHeaderModifier':
			'转发至此后端前修改请求头。',
		'/$defs/SimpleLocalBackendPolicies/properties/tcp': '此后端的 TCP 协议设置。',
		'/$defs/SimpleLocalBackendPolicies/properties/transformations': '修改此后端的请求与响应数据。',
		'/$defs/SimpleLocalBackendSerde/oneOf/0':
			'服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/SimpleLocalBackendSerde/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/SimpleLocalBackendSerde/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/SimpleLocalBackendSerde/oneOf/1': '主机名或 IP 地址',
		'/$defs/SimpleLocalBackendSerde/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/SimpleLocalBackendSerde/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/SubstrateEgress': '为每个请求获取并执行当前的 Substrate 出站策略。',
		'/$defs/SubstrateEgress/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/SubstrateEgress/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/SubstrateEgress/oneOf/0/properties/service/properties/port': '要路由至目标服务的端口。',
		'/$defs/SubstrateEgress/oneOf/1': '主机名或 IP 地址',
		'/$defs/SubstrateEgress/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/SubstrateEgress/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/SubstrateEgress/properties/credentialProviders':
			'可供基于密钥的出站效果使用的凭据提供商，以 `ate-secret://` URI 中的主机标识（authority）作为键。',
		'/$defs/SubstrateEgress/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/SubstrateIngress': '通过 ate-api 解析 Substrate Actor，用于动态路由后端。',
		'/$defs/SubstrateIngress/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/SubstrateIngress/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/SubstrateIngress/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/SubstrateIngress/oneOf/1': '主机名或 IP 地址',
		'/$defs/SubstrateIngress/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/SubstrateIngress/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/SubstrateIngress/properties/cacheTtl':
			'成功分配的 Actor 映射可复用的时长。默认为 5s；设为 0s 可禁用复用。',
		'/$defs/SubstrateIngress/properties/connectTargetPort':
			'已恢复 Worker Pod 上的 atunnel CONNECT 监听器端口。默认为 8443。',
		'/$defs/SubstrateIngress/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/SubstrateIngress/properties/requestParking':
			'休眠 Actor 等待 Worker 容量期间的请求排队缓冲（带上限）。',
		'/$defs/TCP/properties/connectTimeout': '建立后端 TCP 连接允许的最长时间。',
		'/$defs/TCP/properties/keepalives': '后端连接的 TCP 保活设置。',
		'/$defs/TCPFilterOrPolicy/properties/backendTLS': '连接此 TCP 路由后端时使用的 TLS 配置。',
		'/$defs/TLS/properties/alpn': '向下游客户端通告的 ALPN 协议列表。',
		'/$defs/TLS/properties/cipherSuites': '下游 TLS 允许使用的密码套件。',
		'/$defs/TLS/properties/handshakeTimeout': '完成下游 TLS 握手允许的最长时间。',
		'/$defs/TLS/properties/keyExchangeGroups': '允许用于 TLS 协商的密钥交换组。',
		'/$defs/TLS/properties/maxVersion': '允许下游客户端使用的最高 TLS 版本。',
		'/$defs/TLS/properties/minVersion': '允许下游客户端使用的最低 TLS 版本。',
		'/$defs/Tier/properties/contextOver':
			'触发此定价规则的上下文 Token 阈值（超过该值即生效）。默认为 0。',
		'/$defs/Tier/properties/rates': '此层级的定价费率，会覆盖叠加在模型基础费率之上。',
		'/$defs/Tier/properties/serviceTier': '规范化后的实际服务层级；未设置时匹配任意服务层级。',
		'/$defs/TimeoutPolicy/properties/backendRequestTimeout': '上游后端请求允许的最长时间。',
		'/$defs/TimeoutPolicy/properties/requestTimeout':
			'从开始处理下游请求到接收到响应头之间允许的最长时间。此超时不包含响应体传输；如需限制响应体数据帧之间的最大间隔，请使用 `responseIdleTimeout`。',
		'/$defs/TimeoutPolicy/properties/responseIdleTimeout':
			'等待上游响应体下一数据帧的最长时间。\n\n该设置限制网关等待后端返回更多响应数据的时长；处理响应或等待客户端接收数据的耗时不计入其中。\n\n它与另外两个超时字段互为补充，而非重叠：`requestTimeout` 和 `backendRequestTimeout` 在响应头到达后即停止计时，既不限制响应体耗时，也无法区分流式传输是卡死还是缓慢。\n\n未设置或设为 0 时禁用此超时。该超时不适用于协议切换响应，因此已升级的 WebSocket 连接和 CONNECT 隧道不会被此超时终止。',
		'/$defs/TokenCacheConfig/properties/defaultTtl':
			'当令牌端点未返回 `expires_in` 时使用的默认 TTL。默认为 300s。',
		'/$defs/TokenCacheConfig/properties/maxEntries':
			'缓存中最多保留的令牌交换响应条数。设为 0 可禁用缓存。',
		'/$defs/TokenEndpointAuth/oneOf/0': '使用 HTTP Basic 身份认证发送客户端凭据。',
		'/$defs/TokenEndpointAuth/oneOf/1': '在令牌请求体中发送客户端凭据。',
		'/$defs/TokenSpec/properties/source':
			'从传入请求中读取令牌的位置。允许使用 CEL `expression` 源（仅限提取）。',
		'/$defs/TokenSpec/properties/tokenType': 'RFC 8693 令牌类型 URN；省略时默认为 access_token',
		'/$defs/TracingConfig': '动态链路追踪策略配置。',
		'/$defs/TracingConfig/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/TracingConfig/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/TracingConfig/oneOf/0/properties/service/properties/port': '要路由至目标服务的端口。',
		'/$defs/TracingConfig/oneOf/1': '主机名或 IP 地址',
		'/$defs/TracingConfig/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/TracingConfig/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/TracingConfig/properties/attributes': '按属性名索引、要添加的 Span 属性。',
		'/$defs/TracingConfig/properties/clientSampling':
			'客户端采样的可选策略级覆盖项。设置后，将覆盖使用此前端策略的请求的全局配置。仅适用于携带已采样 `traceparent`（`-01`）的请求；对于未采样的追踪请求，请使用 `parentNotSampled`。',
		'/$defs/TracingConfig/properties/export': '导出 Span 的批处理与队列配置。',
		'/$defs/TracingConfig/properties/filter':
			'采用保留（KEEP）语义的可选 CEL 过滤器。设置后，仅当表达式求值为 `true` 时才导出请求的追踪 Span，其余 Span 将被丢弃；未设置时不执行过滤，导出所有已采样 Span。过滤在采样之后生效，仅对已采样的 Span 求值，与 `accessLog.filter` 的保留语义一致（`true` 表示保留）。当字段缺失或求值出错时结果为 `false`，对应 Span 会被丢弃（失败时拒绝导出）。',
		'/$defs/TracingConfig/properties/parentNotSampled':
			'是否对携带未采样标志（`-00`）的 `traceparent` 请求进行追踪（即客户端要求不追踪该请求）。设为 `true` 时，仍会追踪该请求，并向上游转发 `-01` 以便后续服务同步追踪；未设置时，则遵循客户端选择，不予追踪。\n\n任意请求仅会命中 `randomSampling`、`clientSampling` 和 `parentNotSampled` 中的一项，具体由传入的 `traceparent` 决定。',
		'/$defs/TracingConfig/properties/path': '用于导出链路追踪数据的 OTLP HTTP 路径。',
		'/$defs/TracingConfig/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/TracingConfig/properties/protocol': '用于导出链路追踪数据的 OTLP 协议。默认为 HTTP。',
		'/$defs/TracingConfig/properties/randomSampling':
			'随机采样的可选策略级覆盖项。设置后，将覆盖使用此前端策略的请求的全局采样配置。',
		'/$defs/TracingConfig/properties/remove':
			'要从导出的 Span 属性中移除的属性键。\n\n此操作在求值和添加 `attributes` 之前执行，可用于移除默认属性或避免重复。',
		'/$defs/TracingConfig/properties/resources':
			'添加到追踪提供程序（OTel `Resource`）的资源属性，可用于动态设置 `service.name` 等字段。',
		'/$defs/TracingProtocol/oneOf/0': '通过 OTLP/gRPC 导出。',
		'/$defs/TracingProtocol/oneOf/1': '通过 OTLP/HTTP 导出。',
		'/$defs/TrailerSendMode/oneOf/0': '将尾部字段（trailers）发送给外部处理服务。',
		'/$defs/TrailerSendMode/oneOf/1': '不将尾部字段（trailers）发送给外部处理服务。',
		'/$defs/Tunnel/properties/mode': '通过代理发送请求的方式。',
		'/$defs/Tunnel/properties/policies': '连接代理后端时使用的策略',
		'/$defs/Tunnel/properties/proxy': '用于建立连接隧道的代理后端。',
		'/$defs/TunnelMode/oneOf/0':
			'对 TLS 和非 HTTP 传输使用 CONNECT，对明文 HTTP 使用绝对形式（absolute-form）请求。',
		'/$defs/TunnelMode/oneOf/1': '对所有传输（包括明文 HTTP）均使用 CONNECT。',
		'/$defs/UrlRewrite/properties/authority': '在转发请求前应用的主机或端口重写规则。',
		'/$defs/UrlRewrite/properties/path': '在转发请求前应用的路径重写规则。',
		'/$defs/VertexProvider/properties/model':
			'发送给 Vertex AI 的模型 ID，将覆盖客户端请求中的模型。',
		'/$defs/VertexProvider/properties/projectId': 'Vertex AI 使用的 Google Cloud 项目 ID。',
		'/$defs/VertexProvider/properties/region':
			'Vertex AI 区域。特殊值：`global` 使用全局端点，`us` 和 `eu` 使用受限的多区域端点；其他值均视为单区域位置。',
		'/$defs/VirtualModelCallout': '通过调用外部 HTTP 服务来选择虚拟模型的路由目标。',
		'/$defs/VirtualModelCallout/oneOf/0': '服务引用。所引用的服务必须在顶层 services 列表中定义。',
		'/$defs/VirtualModelCallout/oneOf/0/properties/service/properties/name':
			'目标服务的名称，需与顶层 `services` 列表中的定义一致。',
		'/$defs/VirtualModelCallout/oneOf/0/properties/service/properties/port':
			'要路由至目标服务的端口。',
		'/$defs/VirtualModelCallout/oneOf/1': '主机名或 IP 地址',
		'/$defs/VirtualModelCallout/oneOf/1/properties/host': '主机名或 IP 地址',
		'/$defs/VirtualModelCallout/oneOf/2/properties/backend':
			'显式后端引用。所引用的后端必须在顶层 backends 列表中定义。',
		'/$defs/VirtualModelCallout/properties/body':
			'用于计算外部调用请求体的 CEL 表达式。字符串和字节值会直接使用，其他类型的值将进行 JSON 编码。未设置时，直接转发原始请求体。',
		'/$defs/VirtualModelCallout/properties/cache':
			'使用 CEL 表达式作为缓存键来复用外部调用响应。命中缓存时，会基于缓存的响应求值 `transformation`。以会话标识作为缓存键可实现会话粘性路由。TTL 表达式在应用 `transformation` 之前求值，且此时可访问 `callout` 上下文。',
		'/$defs/VirtualModelCallout/properties/failureMode':
			'当外部调用失败、返回非 2xx 或非 JSON 响应，或选定未知模型时的处理策略。默认为 `failClosed`。',
		'/$defs/VirtualModelCallout/properties/headers':
			'通过 CEL 表达式计算并设置到外部调用请求上的请求头。键名可以是普通请求头名称，也可以是 `:path`、`:method` 和 `:authority` 伪请求头。',
		'/$defs/VirtualModelCallout/properties/policies': '连接该服务时使用的后端策略。',
		'/$defs/VirtualModelCallout/properties/transformation':
			'根据外部调用响应计算请求负载字段并覆盖已有值的 CEL 表达式。`callout.headers` 包含响应头，`callout.body` 包含解码后的 JSON 响应体。`model` 字段为必填项，用于从 `llm.models` 中选定目标模型。',
		'/$defs/VirtualModelCalloutFailureMode/oneOf/0': '拒绝请求。',
		'/$defs/VirtualModelCalloutFailureMode/oneOf/1':
			'直接路由至此模型（在 llm.models 中解析），不应用 `transformation`。',
		'/$defs/Webhook/properties/action':
			'决定是执行 Webhook 的判定结果，还是仅进行观察。默认为 `reject`（强制执行）。',
		'/$defs/Webhook/properties/failureMode':
			'当 Webhook 不可达或返回错误时的行为。默认为 `failClosed`。',
		'/$defs/Webhook/properties/forwardHeaderMatches': '需要转发至 Webhook 的传入请求头。',
		'/$defs/Webhook/properties/headers':
			'通过 CEL 表达式计算并设置的 Webhook 请求头。键可以是普通请求头名称，或 `:path`、`:method`、`:authority` 伪请求头；设置 `:path` 将替换默认的 `/request` 或 `/response` 路径。表达式针对原始传入请求求值（与 `transformation` 策略一致），因此 `request.*` 和 `jwt.*` 均指向客户端请求。',
		'/$defs/Webhook/properties/target':
			'接收安全护栏 Webhook 请求的后端，以及连接该后端时使用的后端策略（例如 `backendTLS`）。带有 `https://` 协议的 `host` 会自动使用系统根证书启用 TLS。',
		'/$defs/WebhookFailureMode':
			'定义安全护栏提供商不可达或返回错误时代理的行为。\n\n默认为 `failClosed`。在失败时拒绝模式下，错误会向上传递并拒绝 LLM 请求；在失败时放行模式下，即使提供商故障也会放行请求。',
		'/$defs/WebhookFailureMode/oneOf/0': '当安全护栏提供商不可用时拒绝请求（默认）。',
		'/$defs/WebhookFailureMode/oneOf/1': '当安全护栏提供商不可用时放行请求。',
		'/$defs/frontend.policy': '`frontendPolicies.<id>`。ID：字段名称。',
		'/$defs/llm.apiKey':
			'`llm.policies.apiKey.keys[]` 中的单个条目。带有 `agentgateway.dev/` 前缀的元数据由 agentgateway 管理。ID：自动生成，并存储在 `metadata` 的 `agentgateway.dev/id` 字段中。',
		'/$defs/llm.model': '`llm.models[]` 中的单个条目。ID：`id`（未设置时使用 `name`）。',
		'/$defs/llm.policy':
			'`llm.policies.<id>`。请通过 `llm.apiKey` 管理 `apiKey.keys`。ID：字段名称（如 `apiKey`）。',
		'/$defs/llm.policy/anyOf/8': '通过 llm.apiKey 资源管理 API 密钥。',
		'/$defs/llm.policy/anyOf/8/properties/location': '从传入请求中读取 API 密钥的位置。',
		'/$defs/llm.policy/anyOf/8/properties/mode': '控制请求是否必须携带有效的 API 密钥。',
		'/$defs/llm.provider': '`llm.providers[]` 中的单个条目。ID：`name`。',
		'/$defs/llm.settings': '`llm.gateways`、`llm.port`、`llm.tls` 配置。ID：`default`。',
		'/$defs/llm.settings/properties/gateways':
			'gateways 将 LLM 路由挂载到命名网关，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。省略此项且存在名为 `default` 的网关时，除非已设置 `port`，否则 LLM API 路由将自动挂载到该网关。',
		'/$defs/llm.settings/properties/port':
			'port 定义用于提供 LLM 路由服务的端口。已弃用，请改用 `gateways`。',
		'/$defs/llm.settings/properties/tls':
			'tls 定义使用 `port` 提供 LLM 路由服务时的 TLS 设置。已弃用，请改用 `gateways`。',
		'/$defs/llm.virtualModel': '`llm.virtualModels[]` 中的单个条目。ID：`name`。',
		'/$defs/mcp.policy': '`mcp.policies.<id>`。ID：字段名称。',
		'/$defs/mcp.settings':
			'`mcp.gateways`、`mcp.port`、`mcp.statefulMode`、`mcp.prefixMode`、`mcp.failureMode`、`mcp.sseKeepAlive`、`mcp.dnsRebindingProtection`、`mcp.server` 配置。ID：`default`。',
		'/$defs/mcp.settings/properties/dnsRebindingProtection':
			'按需启用的 MCP DNS 重绑定防护（要求 Host/Origin 为 localhost）。默认关闭；详见 https://github.com/agentgateway/agentgateway/issues/1855。',
		'/$defs/mcp.settings/properties/failureMode':
			'当一个或多个 MCP 目标初始化失败或在扇出调用期间失败时的处理策略。默认为 `failClosed`。',
		'/$defs/mcp.settings/properties/gateways':
			'gateways 将 MCP 路由挂载到命名网关，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。省略此项且存在名为 `default` 的网关时，除非已设置 port，否则 MCP 路由将自动挂载到该网关。',
		'/$defs/mcp.settings/properties/port':
			'port 定义用于提供 LLM 路由服务的端口。已弃用，请改用 `gateways`。',
		'/$defs/mcp.settings/properties/prefixMode':
			'多路复用时工具名称的命名空间规则：`always` 表示始终添加目标名称前缀，`conditional` 表示仅在需要时添加前缀。',
		'/$defs/mcp.settings/properties/server':
			'多路复用多个目标时，覆盖在 `initialize`/`server/discover` 响应中向客户端报告的 MCP `serverInfo` 和网关说明。未设置的字段将回退至默认值。',
		'/$defs/mcp.settings/properties/sseKeepAlive':
			'在长连接 MCP 流上发送 SSE 保活注释的时间间隔。未设置时禁用。当 agentgateway 前置了会主动回收空闲连接的负载均衡器或 API 网关时，建议配置此项。',
		'/$defs/mcp.target': '`mcp.targets[]` 中的单个条目。ID：`name`。',
		'/$defs/modelCatalog':
			'`base` 与 `custom` 模型目录，会在 `config.modelCatalog[]` 之前合并。ID：`default`。',
		'/$defs/modelCatalog/properties/base': '基础模型目录。',
		'/$defs/modelCatalog/properties/custom': '自定义模型目录，优先级高于基础模型目录。',
		'/$defs/traffic.gateway': '`gateways.<id>`，必须包含 `name` 字段。ID：`name`。',
		'/$defs/traffic.gateway/properties/apiKey': '使用 API 密钥对传入请求进行身份认证。',
		'/$defs/traffic.gateway/properties/authorization': '传入 HTTP 请求的授权规则。',
		'/$defs/traffic.gateway/properties/basicAuth':
			'使用 htpasswd 用户数据库中的 Basic Auth 凭据对传入请求进行身份认证。',
		'/$defs/traffic.gateway/properties/bindAddress':
			'bindAddress 指定监听的 IPv4 或 IPv6 地址，环回地址可使用 `127.0.0.1` 或 `::1`。省略时监听所有网络接口（启用 IPv6 的 Unix 系统默认监听 `::`，否则监听 `0.0.0.0`）。',
		'/$defs/traffic.gateway/properties/cors':
			'处理 CORS 预检请求，并为适用的请求附加所配置的 CORS 响应头。',
		'/$defs/traffic.gateway/properties/extAuthz': '通过调用外部鉴权服务对传入请求进行授权。',
		'/$defs/traffic.gateway/properties/extProc': '将请求和响应数据发送至外部处理服务。',
		'/$defs/traffic.gateway/properties/jwtAuth': '使用 JWT Bearer 令牌对传入请求进行身份认证。',
		'/$defs/traffic.gateway/properties/listeners':
			'listeners 在此网关下定义多个命名监听器。设置此项后，顶层网关上仅可配置 `port` 和 `bindAddress`。',
		'/$defs/traffic.gateway/properties/name': '标识此网关的名称。',
		'/$defs/traffic.gateway/properties/oidc': '使用 OIDC 授权码流程对浏览器请求进行身份认证。',
		'/$defs/traffic.gateway/properties/port': 'port 指定此网关监听的端口。',
		'/$defs/traffic.gateway/properties/protocol':
			'protocol 控制此网关接受 HTTP/HTTPS 路由还是 TCP/TLS 路由。省略时默认为 HTTP；配置了 tls 时默认为 HTTPS。',
		'/$defs/traffic.gateway/properties/tls':
			'tls 为此网关启用 HTTPS，不能与 `listeners` 同时配置。',
		'/$defs/traffic.gateway/properties/transformations':
			'修改请求头、响应头、请求体、响应体或元数据。',
		'/$defs/traffic.route': '`routes[]` 中的单个条目，必须包含 `name` 字段。ID：`name`。',
		'/$defs/traffic.route/properties/backends': '此路由用于转发流量的加权后端列表。',
		'/$defs/traffic.route/properties/gateways':
			'gateways 将此路由挂载到命名网关或网关监听器，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。未设置时使用名为 default 的默认网关。',
		'/$defs/traffic.route/properties/hostnames': '支持通配符',
		'/$defs/traffic.route/properties/matches':
			'用于匹配此路由的条件（路径、方法、请求头和查询参数）。',
		'/$defs/traffic.route/properties/name': '此路由的标识名称。',
		'/$defs/traffic.route/properties/namespace': '限定此路由作用域的命名空间。',
		'/$defs/traffic.route/properties/policies': '在选择后端之前应用的路由级策略。',
		'/$defs/traffic.route/properties/ruleName': '此路由内的特定规则名称。',
		'/$defs/traffic.tcpRoute': '`tcpRoutes[]` 中的单个条目，必须包含 `name` 字段。ID：`name`。',
		'/$defs/traffic.tcpRoute/properties/backends': '此 TCP 路由将流量转发到的加权后端。',
		'/$defs/traffic.tcpRoute/properties/gateways':
			'gateways 将此路由挂载到命名 TCP/TLS 网关或网关监听器，格式为 `<gateway-name>` 或 `<gateway-name>/<listener-name>`（用于挂载到网关内的特定监听器）。未设置时使用名为 default 的默认网关。',
		'/$defs/traffic.tcpRoute/properties/hostnames': '支持通配符',
		'/$defs/traffic.tcpRoute/properties/name': '此路由的标识名称。',
		'/$defs/traffic.tcpRoute/properties/namespace': '限定此路由作用域的命名空间。',
		'/$defs/traffic.tcpRoute/properties/policies': '应用于此路由流量的 TCP 级策略。',
		'/$defs/traffic.tcpRoute/properties/ruleName': '此路由内的特定规则名称。',
		'/$defs/ui.policy': '`ui.policies.<id>`。ID：字段名称。',
		'/properties/backends':
			'backends 定义可供路由和策略引用的显式后端。\n路由和策略通常使用内联后端，但通过此配置可在不同配置间复用同一后端。',
		'/properties/binds':
			'binds 定义用于配置代理的底层 API。\n每个绑定对应代理监听的单个端口，以及该端口的完整配置（监听器、路由和后端）。\n此字段已弃用，建议改用 `gateways` 和 `routes`。',
		'/properties/config':
			'config 定义 DNS、管理界面、网络、可观测性及会话管理等顶层设置。与其他配置段不同，除支持动态热重载的 modelCatalog 和 standardAttributes 外，其余设置仅在启动时生效。',
		'/properties/frontendPolicies': 'frontendPolicies 定义适用于所有流量的顶层策略。',
		'/properties/gateways':
			'gateways 定义代理的流量入口，用于配置可供各项功能（LLM、MCP 和 UI）及路由挂载的端口与监听器。\n每个网关定义一个代理监听端口，并可为该端口配置 TLS 设置。',
		'/properties/llm':
			'llm 定义代理对外提供的一组 LLM 模型。配置后，这些模型将在关联的 `gateways` 下通过标准服务路径提供服务（如 `/v1/models`、`/v1/chat/completions` 等）。',
		'/properties/mcp':
			'mcp 定义代理对外暴露的一组 MCP 服务器。配置后，这些服务器将在关联的 `gateways` 下通过 /mcp 和 /sse 路径提供服务。\n列表中的所有 MCP 服务器会聚合为单个虚拟 MCP 服务器对外提供服务。',
		'/properties/policies':
			'policies 定义可附加到其他各类配置的额外策略。\n这是一项高级功能；通常建议使用路由或网关下的内联 `policies` 字段。',
		'/properties/routeGroups':
			'routeGroups 定义一组用于路由委派的路由组。这是一项主要用于测试的高级功能。',
		'/properties/routes': 'routes 定义附加到一个或多个具名网关的 HTTP 路由。',
		'/properties/services':
			'services 定义代理可路由到的服务集合，由 `workloads` 组成。\n这是一项主要用于测试的高级功能；通常更建议在路由和策略中使用内联 `backends`。',
		'/properties/tcpRoutes': 'tcpRoutes 定义附加到一个或多个具名 TCP/TLS 网关的 TCP 路由。',
		'/properties/ui':
			'ui 定义如何通过挂载到 `gateways` 对外暴露 UI 及其后端，并可选择性地为 UI 流量应用策略。\n对外暴露 UI 时，强烈建议启用身份认证（通常使用 OIDC）。',
		'/properties/workloads':
			'workloads 定义代理可提供服务的工作负载集合，由 `services` 进行选择。\n这是一项主要用于测试的高级功能；通常更建议在路由和策略中使用内联 `backends`。'
	},
	cel: {
		'/': "用于 JSON 序列化与反序列化的自有版本 Executor。\n\n`ExecutorSerde` 是一种完全持有所有权的表示形式，可从 JSON 反序列化并保存，随后转换为 `Executor<'_>` 供 CEL 表达式求值使用。\n\nJSON -> ExecutorSerde -> Executor<'_> -> CEL -> JSON 的转换流程应保持一致。",
		'/properties/apiKey':
			'`apiKey` 包含已校验 API 密钥的声明信息，仅在启用 API 密钥策略时存在。除 `key` 外，用户提供的元数据字段也会展平到该对象中（例如 `apiKey.group`）。元数据值为普通 JSON，不会按机密信息处理。',
		'/properties/apiKey/properties/key':
			'API 密钥值。默认已脱敏，如需获取实际值请调用 `apiKey.key.unredacted()`。',
		'/properties/backend': '`backend` 包含当前所使用后端的相关信息。',
		'/properties/backend/properties/endpoint':
			'直接寻址后端解析出的目标，网络端点包含端口号。Service 后端不提供该字段，因为其工作负载端点会单独选择。',
		'/properties/backend/properties/name':
			'当前所使用后端的名称，例如 `my-service` 或 `service/my-namespace/my-service:8080`。',
		'/properties/backend/properties/protocol': '后端的协议。',
		'/properties/backend/properties/type': '后端的类型。',
		'/properties/basicAuth':
			'`basicAuth` 包含已校验基本身份认证凭据的声明信息，仅在启用基本身份认证策略时存在。',
		'/properties/destination': '`destination` 包含下游请求到达 agentgateway 时的目标地址属性。',
		'/properties/destination/properties/address': '下游请求到达 agentgateway 时的目标 IP 地址。',
		'/properties/destination/properties/hostname':
			'请求的目标主机名（已知时提供）。对于 TLS 连接，该值为嗅探到的 SNI。',
		'/properties/destination/properties/port': '下游请求到达 agentgateway 时的目标端口。',
		'/properties/env':
			'`env` 包含暴露给 CEL 的部分进程环境属性。该字段不会暴露原始环境变量，仅包含一组预定义的常用变量。',
		'/properties/env/properties/gateway': '当前实例所属的 Gateway（在 Kubernetes 上运行时提供）。',
		'/properties/env/properties/namespace': 'Pod 所在的命名空间（在 Kubernetes 上运行时提供）。',
		'/properties/env/properties/podName': 'Pod 名称（在 Kubernetes 上运行时提供）。',
		'/properties/extauthz': '`extauthz` 包含来自 ext_authz 过滤器的动态元数据。',
		'/properties/extproc': '`extproc` 包含来自 ext_proc 过滤器的动态元数据。',
		'/properties/guardrails':
			'`guardrails` 包含请求阶段或响应阶段的提示词安全护栏评估记录。仅在请求完成后执行的 CEL 表达式（如日志和指标字段）中存在。',
		'/properties/guardrails/items': '记录单次提示词安全护栏评估结果。',
		'/properties/guardrails/items/properties/action': '护栏采取的处置动作。',
		'/properties/guardrails/items/properties/actionReason': '护栏为其处置动作上报的原因。',
		'/properties/guardrails/items/properties/assessments':
			'护栏提供商上报的评估详情，已脱敏为仅保留元数据，绝不包含正文内容字段（例如匹配到的文本）。',
		'/properties/guardrails/items/properties/guard': '所评估的护栏类型，例如 `bedrockGuardrails`。',
		'/properties/guardrails/items/properties/guardrailId': '已配置的护栏标识符。',
		'/properties/guardrails/items/properties/guardrailVersion': '已配置的护栏版本。',
		'/properties/guardrails/items/properties/phase':
			'护栏执行评估所处的阶段：`request` 或 `response`。',
		'/properties/jwt': '`jwt` 包含已校验 JWT 令牌中的声明（claim），仅在启用 JWT 策略时存在。',
		'/properties/jwt/properties/rawToken':
			'原始 Bearer 令牌。默认已脱敏，如需获取实际值请调用 `jwt.rawToken.unredacted()`。',
		'/properties/llm': '`llm` 包含 LLM 请求或响应的相关属性，仅在使用 `ai` 后端时存在。',
		'/properties/llm/properties/audioSeconds':
			'输入音频的时长（秒），适用于按时长而非按 Token 计费的模型（例如 `whisper-1`）。',
		'/properties/llm/properties/cacheCreationInputTokens': '写入缓存的 Token 数（产生费用）。',
		'/properties/llm/properties/cachedInputTokens':
			'输入/提示词中从缓存读取的 Token 数（可节省费用）。',
		'/properties/llm/properties/completion':
			'LLM 返回的输出内容。警告：对于大型响应，访问该字段会带来一定的性能开销。',
		'/properties/llm/properties/cost':
			'根据模型计费目录计算出的本次请求实际费用（USD）。当模型无法定价时该字段为空。',
		'/properties/llm/properties/costRates':
			'经阶梯定价选择后生效的模型目录单价（单位：USD / 每百万 Token）。当模型无法定价时该字段为空。',
		'/properties/llm/properties/countTokens':
			'调用 Token 计数接口时请求中的 Token 数。由于不会实际消耗输入 Token，这些 Token 不计入输入 Token 数。',
		'/properties/llm/properties/finishReasons':
			'提供商结束生成的原因列表，每个返回候选项对应一项。',
		'/properties/llm/properties/inputAudioTokens': '输入/提示词中的音频 Token 数。',
		'/properties/llm/properties/inputImageTokens': '输入/提示词中的图像 Token 数。',
		'/properties/llm/properties/inputTextTokens':
			'输入/提示词中的文本 Token 数。注意：仅当多模态调用将总 Token 数按文本/图像/音频拆分上报时才会设置该字段；常规纯文本调用中该字段为空。',
		'/properties/llm/properties/inputTokens':
			'输入/提示词中的总 Token 数，包含从缓存读取及写入缓存的 Token。该字段在各提供商之间语义一致。',
		'/properties/llm/properties/model':
			'实际处理该请求的模型在模型目录中的元数据。当模型不在目录中时该字段为空。',
		'/properties/llm/properties/model/properties/capabilities':
			'支持的能力特性。未设置的字段表示未知。',
		'/properties/llm/properties/model/properties/capabilities/properties/reasoning':
			'模型是否支持推理能力。',
		'/properties/llm/properties/model/properties/capabilities/properties/structuredOutput':
			'模型是否支持 JSON Schema 结构化输出。',
		'/properties/llm/properties/model/properties/capabilities/properties/temperature':
			'模型是否接受 temperature 参数。',
		'/properties/llm/properties/model/properties/capabilities/properties/toolCall':
			'模型是否支持工具调用。',
		'/properties/llm/properties/model/properties/id': '请求解析对应的目录模型 ID。',
		'/properties/llm/properties/model/properties/limits': 'Token 上限。',
		'/properties/llm/properties/model/properties/limits/properties/context':
			'总上下文窗口大小，由输入和输出共享。',
		'/properties/llm/properties/model/properties/limits/properties/input':
			'最大输入 Token 数（当其限制严于上下文窗口上限时设置）。',
		'/properties/llm/properties/model/properties/limits/properties/output': '最大输出 Token 数。',
		'/properties/llm/properties/model/properties/modalities': '支持的输入与输出模态。',
		'/properties/llm/properties/model/properties/modalities/properties/input':
			'输入模态，例如 text、image、pdf、audio 或 video。',
		'/properties/llm/properties/model/properties/modalities/properties/output':
			'输出模态，例如 text、image、audio 或 video。',
		'/properties/llm/properties/model/properties/name': '可读的显示名称。',
		'/properties/llm/properties/model/properties/reasoning': '推理能力的控制方式。',
		'/properties/llm/properties/model/properties/reasoning/properties/budgetTokens':
			'支持的推理 Token 预算范围。',
		'/properties/llm/properties/model/properties/reasoning/properties/budgetTokens/properties/max':
			'最大推理 Token 预算。',
		'/properties/llm/properties/model/properties/reasoning/properties/budgetTokens/properties/min':
			'最小推理 Token 预算。',
		'/properties/llm/properties/model/properties/reasoning/properties/effort':
			'支持的推理强度级别。',
		'/properties/llm/properties/model/properties/reasoning/properties/toggle':
			'是否支持开关推理功能。',
		'/properties/llm/properties/model/properties/released':
			'发布日期，格式为 YYYY-MM-DD 或 YYYY-MM。',
		'/properties/llm/properties/model/properties/status':
			'生命周期阶段（alpha、beta、deprecated）；未设置表示已正式发布（GA）。',
		'/properties/llm/properties/model/properties/tags': '该模型的自由格式能力/路由标签。',
		'/properties/llm/properties/originalModel':
			'客户端原始请求的模型，未经虚拟模型、别名、提供商覆盖或请求体重写。当模型未被重写时，该值等于 `requestModel`。',
		'/properties/llm/properties/outputAudioTokens':
			'输出中的音频 Token 数。注意：仅当多模态调用将总 Token 数按文本/图像/音频拆分上报时才会设置该字段；常规纯文本调用中该字段为空。',
		'/properties/llm/properties/outputImageTokens': '输出中的图像 Token 数。',
		'/properties/llm/properties/outputTextTokens': '输出中的文本 Token 数。',
		'/properties/llm/properties/outputTokens': '输出中的 Token 数。',
		'/properties/llm/properties/params': 'LLM 请求的参数。',
		'/properties/llm/properties/params/properties/reasoning_effort':
			'客户端请求的推理强度：对应 OpenAI 的 `reasoning_effort` 或 `reasoning.effort`、Anthropic 的 `output_config.effort` 或 Gemini 的 `thinkingLevel`。若请求未指定则该字段为空，此时沿用提供商默认设置。',
		'/properties/llm/properties/prompt':
			'发送给 LLM 的提示词。警告：对于大型提示词，访问该字段会带来一定的性能开销。',
		'/properties/llm/properties/prompt/items': 'SimpleChatCompletionMessage 表示简化的对话消息。',
		'/properties/llm/properties/prompt/items/properties/content': '消息的文本内容。',
		'/properties/llm/properties/prompt/items/properties/role':
			'消息角色，例如 "system"、"user" 或 "assistant"。',
		'/properties/llm/properties/provider': '该 LLM 的模型提供商。',
		'/properties/llm/properties/providerInputTokens':
			'提供商上报的输入/提示词 Token 数。各提供商的统计口径并不一致：部分提供商包含缓存 Token，而另一些则不包含。',
		'/properties/llm/properties/providerTotalTokens':
			'提供商上报的本次请求 Token 总数。各提供商的统计口径并不一致，部分提供商包含缓存输入 Token，而另一些则不包含。',
		'/properties/llm/properties/reasoningTokens': '输出中的推理 Token 数。',
		'/properties/llm/properties/requestModel':
			'LLM 请求中指定的模型。在 LLM 处理及提供商覆盖之前，该值从入站 URL 或请求体中提取，可能与最终实际使用的模型不同。',
		'/properties/llm/properties/responseId': '提供商为该响应分配的标识符。',
		'/properties/llm/properties/responseModel': '实际处理并返回该 LLM 响应的模型。',
		'/properties/llm/properties/serviceTier': '提供商处理该请求所使用的服务层级。',
		'/properties/llm/properties/streaming':
			'LLM 响应是否为流式传输。若为流式响应，部分字段的值可能因在响应流程中的访问时机不同而存在差异。',
		'/properties/llm/properties/timePerOutputToken':
			'从收到首个响应 Token 到响应完成期间，每个输出 Token 的平均耗时。',
		'/properties/llm/properties/timeToFirstToken': '从请求开始到收到首个响应 Token 的耗时。',
		'/properties/llm/properties/toolCalls':
			'LLM 返回的工具调用列表。警告：对于大型响应，访问该字段会带来一定的性能开销。',
		'/properties/llm/properties/toolCalls/items':
			'ToolCall 表示面向可观测性暴露的单次工具/函数调用。',
		'/properties/llm/properties/totalTokens':
			'本次请求的输入与输出 Token 总数。其中输入 Token 包含从缓存读取及写入缓存的 Token，因此在各提供商之间语义一致。',
		'/properties/llmRequest':
			'`llmRequest` 在路由和 LLM 策略执行期间包含原始 JSON 格式的 LLM 请求。在 LLM 处理之后执行的策略（例如日志）中不包含此字段。',
		'/properties/mcp':
			'`mcp` 包含 MCP 请求的相关属性。请求阶段的 CEL 包含标识字段（`tool`、`prompt`、`resource`、`task`）及 `methodName`；请求完成后的 CEL 还可能包含 `sessionId`、工具负载和列表结果。',
		'/properties/mcp/properties/params':
			'当前请求参数，结构与 MCP 请求中的 `params` 对象相同。仅在请求阶段的 CEL 护栏求值期间可用。',
		'/properties/mcp/properties/prompt/properties/name': '该资源的名称。',
		'/properties/mcp/properties/prompt/properties/target': '该资源所属的目标。',
		'/properties/mcp/properties/promptsList':
			'返回给客户端的最终 prompts/list 结果（可用时提供）。',
		'/properties/mcp/properties/resource/properties/name': '该资源的名称。',
		'/properties/mcp/properties/resource/properties/target': '该资源所属的目标。',
		'/properties/mcp/properties/resourceTemplatesList':
			'返回给客户端的最终 resources/templates/list 结果（可用时提供）。',
		'/properties/mcp/properties/resourcesList':
			'返回给客户端的最终 resources/list 结果（可用时提供）。',
		'/properties/mcp/properties/result':
			'当前响应结果，结构与 MCP 响应中的 `result` 对象相同。仅在响应阶段的 CEL 护栏求值期间可用。',
		'/properties/mcp/properties/target/properties/name': '当前目标级操作对应的 MCP 目标。',
		'/properties/mcp/properties/task/properties/name': '任务 ID。',
		'/properties/mcp/properties/task/properties/target': '处理该任务的目标。',
		'/properties/mcp/properties/tool/properties/arguments': '传递给工具调用的 JSON 参数。',
		'/properties/mcp/properties/tool/properties/error': '最终的 JSON-RPC 错误负载（可用时提供）。',
		'/properties/mcp/properties/tool/properties/name': '解析后发送至上游目标的工具名称。',
		'/properties/mcp/properties/tool/properties/result': '最终的工具结果负载（可用时提供）。',
		'/properties/mcp/properties/tool/properties/target': '经多路复用解析后处理该工具调用的目标。',
		'/properties/mcp/properties/toolsList': '返回给客户端的最终 tools/list 结果（可用时提供）。',
		'/properties/mcpGuardrails':
			'`mcpGuardrails` 包含由 mcpGuardrails 策略处理器返回的动态元数据。',
		'/properties/metadata': '`metadata` 包含由转换元数据表达式设置的值。',
		'/properties/proxy': '`proxy` 包含请求的代理耗时信息。',
		'/properties/proxy/properties/bind': '接收该请求的端口绑定。',
		'/properties/proxy/properties/error': '请求失败并由网关合成响应时的最终网关错误。',
		'/properties/proxy/properties/error/properties/message':
			'可读的失败详情，具体文案可能会发生变化。',
		'/properties/proxy/properties/error/properties/reason':
			'失败的大类原因，例如 `UpstreamFailure` 或 `Timeout`。',
		'/properties/proxy/properties/gateway': '选中的 Gateway。',
		'/properties/proxy/properties/gateway/properties/name': '选中 Gateway 的名称。',
		'/properties/proxy/properties/gateway/properties/namespace': '选中 Gateway 的命名空间。',
		'/properties/proxy/properties/listener': '选中的监听器。',
		'/properties/proxy/properties/listener/properties/name': '选中监听器的名称。',
		'/properties/proxy/properties/requestProcessingDuration':
			'发起主出站调用之前处理请求所花费的时间。',
		'/properties/proxy/properties/responseProcessingDuration':
			'在向下游发送响应之前处理主出站响应所花费的时间。',
		'/properties/proxy/properties/route': '选中的路由。',
		'/properties/proxy/properties/route/properties/kind': '选中路由的类型。',
		'/properties/proxy/properties/route/properties/name': '选中路由的名称。',
		'/properties/proxy/properties/route/properties/namespace': '选中路由的命名空间。',
		'/properties/proxy/properties/route/properties/rule': '选中的路由规则名称（可用时提供）。',
		'/properties/proxy/properties/upstreamDuration': '等待主出站调用所花费的时间。',
		'/properties/request': '`request` 包含入站 HTTP 请求的相关属性。',
		'/properties/request/properties/agent': '发送该请求的 Agent 运行框架。',
		'/properties/request/properties/agent/properties/session':
			'请求所属的 Agent 会话，来自 `standardAttributes.session`，或从常见 Agent 请求头（如 `x-claude-code-session-id`）自动识别。',
		'/properties/request/properties/body':
			'请求体，最多缓冲至 `maxBufferSize`。若请求体超过最大缓冲大小，该字段不可用且求值将失败。在表达式中引用此属性会触发请求体缓冲。',
		'/properties/request/properties/bodyPrefix':
			'最多缓冲至 `maxBufferSize` 的请求体。若完整请求体超过上限，该字段包含前 `maxBufferSize` 字节的内容。',
		'/properties/request/properties/endTime': '请求完成的时间。',
		'/properties/request/properties/headers': '请求的 HTTP 请求头。',
		'/properties/request/properties/host': '请求的主机名，例如 `example.com`。',
		'/properties/request/properties/method': '请求的 HTTP 方法，例如 `GET`。',
		'/properties/request/properties/path': '请求 URI 的路径，例如 `/path`。',
		'/properties/request/properties/pathAndQuery':
			'请求 URI 的路径与查询参数，例如 `/path?foo=bar`。',
		'/properties/request/properties/scheme': '请求的协议方案，例如 `https`。',
		'/properties/request/properties/startTime': '请求开始的时间。',
		'/properties/request/properties/uri': '请求的完整 URI，例如 `http://example.com/path`。',
		'/properties/request/properties/version': '请求的协议版本，例如 `HTTP/1.1`。',
		'/properties/response': '`response` 包含 HTTP 响应的相关属性。',
		'/properties/response/properties/body':
			'响应体，最多缓冲至 `maxBufferSize`。若响应体超过最大缓冲大小，该字段不可用且求值将失败。在表达式中引用此属性会触发响应体缓冲。',
		'/properties/response/properties/bodyPrefix':
			'最多缓冲至 `maxBufferSize` 的响应体。若完整响应体超过上限，该字段包含前 `maxBufferSize` 字节的内容。',
		'/properties/response/properties/code': '响应的 HTTP 状态码。',
		'/properties/response/properties/grpcStatus': '响应的 gRPC 状态码（存在时提供）。',
		'/properties/response/properties/headers': '响应的 HTTP 响应头。',
		'/properties/source': '`source` 包含请求来源的相关属性。',
		'/properties/source/properties/address': '下游连接的 IP 地址。',
		'/properties/source/properties/certificate':
			'下游客户端证书的 PEM 内容。仅当客户端在 TLS 握手期间提供证书时存在。',
		'/properties/source/properties/connectHeaders':
			'当该数据流源自 HTTP CONNECT 隧道时的 CONNECT 请求头，否则为空。在 CEL 中以 `source.connectHeaders` 暴露，支持与 `request.headers` 相同的访问方式（索引访问、`join()`、`split()` 等）。\n\nCONNECT 请求头由客户端提供且在传输层未经身份认证，因此涉及信任决策时应校验其值（例如校验签名或签发者），而不应仅凭请求头存在即予以信任。',
		'/properties/source/properties/identity': '下游连接的 Istio SPIFFE 身份标识（可用时提供）。',
		'/properties/source/properties/identity/properties/namespace': '该身份的命名空间。',
		'/properties/source/properties/identity/properties/serviceAccount': '该身份的服务账号。',
		'/properties/source/properties/identity/properties/trustDomain': '该身份的信任域。',
		'/properties/source/properties/issuer': '下游证书的签发者，可用时提供。',
		'/properties/source/properties/port': '下游连接的端口。',
		'/properties/source/properties/rawAddress':
			'下游连接的原始 TCP 对端 IP 地址。使用 PROXY 等隧道协议时，该值可能与 `address` 不同。',
		'/properties/source/properties/rawPort':
			'下游连接的原始 TCP 对端端口。使用 PROXY 等隧道协议时，该值可能与 `port` 不同。',
		'/properties/source/properties/spiffeId':
			'下游客户端证书中的原始 SPIFFE ID（首个 `spiffe://` URI SAN），存在时提供。与 `identity` 不同，该字段适用于任意 SPIFFE ID，而不仅限于 Istio 的 `spiffe://td/ns/<ns>/sa/<sa>` 格式。',
		'/properties/source/properties/subject': '下游证书的主体信息，可用时提供。',
		'/properties/source/properties/subjectAltNames':
			'下游证书中的主体备用名称（SAN），可用时提供。',
		'/properties/source/properties/subjectCn': '下游证书主体的通用名称（CN），可用时提供。',
		'/properties/source/properties/tls':
			'当 agentgateway 终结下游连接的 TLS 时记录的 TLS 握手信息，包括客户端提供的密码套件和密钥交换组，以及最终协商确定的版本、密码套件和密钥交换组。明文连接和透传至后端的 TLS 连接不包含该字段。',
		'/properties/source/properties/tls/properties/cipherSuite':
			'协商确定的密码套件，例如 `TLS13_AES_256_GCM_SHA384` 或 `TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384`。',
		'/properties/source/properties/tls/properties/keyExchangeGroup':
			'协商确定的密钥交换组，例如 `X25519_MLKEM768` 或 `X25519`。若握手未执行密钥交换（例如复用 TLS 1.2 会话），则该字段为空。',
		'/properties/source/properties/tls/properties/offeredCipherSuites':
			'客户端提供的密码套件列表，按客户端偏好顺序排列，已剔除 GREASE 值，最多保留前 64 项。支持 TLS 1.3 的客户端至少会列出一个名称以 `TLS13_` 开头的 TLS 1.3 套件。',
		'/properties/source/properties/tls/properties/offeredKeyExchangeGroups':
			'客户端提供的密钥交换组列表（来自其 `supported_groups` 扩展），按客户端偏好顺序排列，已剔除 GREASE 值，最多保留前 64 项。',
		'/properties/source/properties/tls/properties/version': '协商确定的协议版本：`1.3` 或 `1.2`。',
		'/properties/source/properties/unverifiedWorkload':
			'下游连接的工作负载上下文，按源 IP 从工作负载发现存储中解析得到。当源 Pod 已记录在控制器的工作负载发现存储中时可用。\n\n这些字段嵌套在 `unverified` 下，以标明它们基于源 IP 推导（未经过加密身份认证）。对于信任敏感的校验场景，策略编写者应优先使用 `source.identity.*`。',
		'/properties/source/properties/unverifiedWorkload/properties/name': '源工作负载的 Pod 名称。',
		'/properties/source/properties/unverifiedWorkload/properties/namespace':
			'源工作负载的命名空间。',
		'/properties/source/properties/unverifiedWorkload/properties/serviceAccount':
			'源工作负载的服务账号。',
		'/properties/upstreamCalls':
			'`upstreamCalls` 列出为本次请求发起的所有出站调用（例如 MCP 目标调用和策略外呼）。仅当访问日志表达式引用该字段时才会填充。其中的请求头为发送给后端的请求头，而 `request.headers` 仍保留客户端的原始请求头。',
		'/properties/upstreamCalls/items/properties/duration':
			'从 DNS 解析之前直至收到响应头的总耗时（包含建立连接的时间）。',
		'/properties/upstreamCalls/items/properties/error':
			'调用失败时的错误描述，具体措辞可能会随版本变更。',
		'/properties/upstreamCalls/items/properties/kind':
			'调用类别：`Primary`（后端请求）或 `Policy`（策略外呼）。',
		'/properties/upstreamCalls/items/properties/kind/oneOf/0': '主后端调用。',
		'/properties/upstreamCalls/items/properties/kind/oneOf/1': '策略执行期间发起的外部调用。',
		'/properties/upstreamCalls/items/properties/kind/oneOf/2': '流量镜像调用。',
		'/properties/upstreamCalls/items/properties/request/properties/headers':
			'完成后端身份认证后发送至后端的请求头，不含隧道代理凭据。',
		'/properties/upstreamCalls/items/properties/response/properties/code':
			'HTTP 状态码。未收到响应时为空。',
		'/properties/upstreamCalls/items/properties/response/properties/grpcStatus':
			'从响应头或响应尾部（trailer）获取的 gRPC 状态码。在访问日志写入之后到达的尾部不包含在内。',
		'/properties/upstreamCalls/items/properties/subtype':
			'调用子类型：`Http`、`Llm`、`Mcp`、`ExtAuthz`、`Substrate`、`ExtProc`、`Guardrail`、`RateLimit`、`Oidc`、`Callout` 或自定义子类型名称。',
		'/properties/upstreamCalls/items/properties/target':
			'对于 MCP 调用为 MCP 目标名称，其余情况为连接地址（host:port）。'
	}
};

export default zhCNSchema;
