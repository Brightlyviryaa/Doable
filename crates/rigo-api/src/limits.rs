//! Every bound on what this service holds in memory.

use std::time::Duration;

/// A request body.
pub const MAX_BODY: usize = 1024 * 1024;
/// For skills and their files, of up to 2 million characters.
pub const MAX_SKILL_BODY: usize = 8 * 1024 * 1024;
/// For a query, including the wait for a connection.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Servers of projects close idle connections after 5 seconds; stop using them before that.
pub const SERVER_IDLE: Duration = Duration::from_secs(4);
/// How long open requests get to finish.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// Messages on their way to the WebSocket server. Later ones are dropped.
pub const MAX_BROADCASTS: usize = 64;
pub const BROADCAST_TIMEOUT: Duration = Duration::from_secs(5);

/// Clients the rate limiter remembers at once.
pub const MAX_RATE_KEYS: usize = 50_000;

/// For an answer of Stripe.
pub const PAYMENT_TIMEOUT: Duration = Duration::from_secs(30);
/// For a service with AI models to list them.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_MODELS_BODY: usize = 8 * 1024 * 1024;
pub const MAX_MODELS: usize = 5_000;
/// For a service to make embeddings, and how much they may be.
pub const EMBEDDING_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_EMBEDDINGS: usize = 32 * 1024 * 1024;
/// For a model to answer, and to say anything at all.
pub const CHAT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const CHAT_SILENCE: Duration = Duration::from_secs(120);
/// Answers of models that apps wait for at once, and how long one may be.
pub const MAX_APP_CHATS: usize = 512;
pub const MAX_SAID: usize = 4 * 1024 * 1024;
/// A conversation or the texts for embeddings.
pub const MAX_SPOKEN: usize = 8 * 1024 * 1024;
/// That the server of a project may reach.
pub const MAX_HOSTS: usize = 500;
/// For one question to Cloudflare.
pub const CLOUDFLARE_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_CLOUDFLARE_ANSWER: usize = 2 << 20;
/// DNS records that are looked through.
pub const MAX_WILDCARDS: usize = 200;
/// Messages of a conversation, the last ones, that an admin sees at once.
pub const MAX_TRANSCRIPT: i64 = 5000;
/// For finding a domain.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
/// For Caddy to read its configuration again.
pub const RELOAD_TIMEOUT: Duration = Duration::from_secs(10);

/// A bundle of the marketplace, packed and unpacked.
pub const MAX_BUNDLE: usize = 16 * 1024 * 1024;
/// The files in a zip, also those that are not looked at.
pub const MAX_BUNDLE_FILES: usize = 20_000;
/// A repository on GitHub, as a zip.
pub const MAX_REPOSITORY: usize = 64 * 1024 * 1024;
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
/// Zips that are read at once. Others wait.
pub const MAX_IMPORTS: usize = 2;

/// Files of a project that are copied for a remix. Larger ones are left out.
pub const MAX_REMIX_FILE: u64 = 1024 * 1024;
pub const MAX_REMIX_FILES: usize = 10_000;
pub const MAX_REMIX: usize = 256 * 1024 * 1024;
pub const REMIX_TIMEOUT: Duration = Duration::from_secs(120);

/// Projects that wait for their first picture.
pub const MAX_PICTURES: usize = 100;
/// Browsers that look at previews at the same time. Each takes a few hundred MB.
pub const MAX_BROWSERS: usize = 2;
/// To open a page and look at it.
pub const PICTURE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long files that the AI made can be downloaded.
pub const ARTIFACT_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Changes of one element that the visual editor saves at once.
pub const MAX_CHANGES: usize = 100;
/// A file in the editor, and the JSON that it comes in.
pub const MAX_FILE: usize = 10 * 1024 * 1024;
pub const MAX_FILE_BODY: usize = 24 * 1024 * 1024;
/// The files of a project that are shown.
pub const MAX_LISTED: usize = 20_000;
/// A project as a zip, before it is packed. Others wait for their turn.
pub const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;
pub const MAX_DOWNLOADS: usize = 2;

/// For taking a project out of the database.
pub const DELETE_TIMEOUT: Duration = Duration::from_secs(60);

/// What another program may say, such as git.
pub const MAX_OUTPUT: usize = 10 * 1024 * 1024;
/// For moving commits from or to GitHub.
pub const REMOTE_TIMEOUT: Duration = Duration::from_secs(120);
/// Projects that move commits from or to GitHub at the same time.
pub const MAX_REMOTES: usize = 8;
/// Of a repository that is imported, in KiB, as GitHub counts.
pub const MAX_GITHUB_REPOSITORY: i64 = 1024 * 1024;
pub const MAX_GITHUB_ANSWER: usize = 4 * 1024 * 1024;
/// What GitHub tells about a push.
pub const MAX_PUSH_EVENT: usize = 5 * 1024 * 1024;
/// Projects that are connected to one repository, which learn of a push.
pub const MAX_CONNECTED: i64 = 20;
/// Of an imported project, that are searched for what it uses, and of one of them.
pub const MAX_SEARCHED_FILES: usize = 5000;
pub const MAX_SEARCHED: u64 = 512 * 1024;
/// For one question to a service that users connect.
pub const SERVICE_TIMEOUT: Duration = Duration::from_secs(30);
/// For finding out whether a service is there.
pub const REACH_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_SERVICE_ANSWER: usize = 4 * 1024 * 1024;
/// Seconds for allowing access at a service.
pub const CONSENT_LIFE: i64 = 10 * 60;
/// A new project at Supabase takes a while until it works.
pub const PROVISION_TIMEOUT: Duration = Duration::from_secs(120);
pub const PROVISION_INTERVAL: Duration = Duration::from_secs(3);
/// Projects that are being made at Supabase at once, one for each user.
pub const MAX_PROVISIONS: usize = 64;
pub const GIT_TIMEOUT: Duration = Duration::from_secs(30);
/// The contents that are shown with a comparison, and of how many files.
pub const MAX_COMPARED: usize = 8 * 1024 * 1024;
pub const MAX_COMPARED_FILES: usize = 200;
/// A snapshot of a project. Larger files are left out.
pub const MAX_SNAPSHOT_FILE: u64 = 1024 * 1024;
pub const MAX_SNAPSHOT_FILES: usize = 10_000;
pub const MAX_SNAPSHOT: usize = 64 * 1024 * 1024;
/// Projects that are read or compared as a whole at once. Others wait.
pub const MAX_READERS: usize = 2;

/// What the search for security problems looks at, and how many it finds.
pub const MAX_SCANNED_FILE: u64 = 512 * 1024;
pub const MAX_SCANNED_FILES: usize = 500;
pub const MAX_FINDINGS: usize = 1_000;
/// For npm to ask about known problems of packages.
pub const PACKAGES_TIMEOUT: Duration = Duration::from_secs(30);

/// Tokens that the AI is told about a project at most. This only shows how much
/// of it is used.
pub const MAX_CONTEXT: usize = 12_000;

/// Published apps that are shown to admins, those that run first.
pub const MAX_INSTANCES: i32 = 1000;

/// For asking the system about them.
pub const SYSTEM_TIMEOUT: Duration = Duration::from_secs(8);

/// How long their use of the processor is measured.
pub const CPU_SAMPLE: Duration = Duration::from_millis(200);

/// Letters that are sent at once.
pub const MAIL_BATCH: i32 = 10;
/// For one of them, with everything that is asked for it.
pub const MAIL_TIMEOUT: Duration = Duration::from_secs(60);
/// What a mail service may answer.
pub const MAX_MAIL_ANSWER: usize = 64 * 1024;

/// Passwords that are hashed at once, which takes 64 MB each. Others wait.
pub const MAX_HASHES: usize = 4;

/// For GitHub or Google to say who someone is, and how much they may say.
pub const SOCIAL_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_SOCIAL_ANSWER: usize = 1024 * 1024;

/// For a server of the Model Context Protocol to answer, a program among them,
/// and to be reached at all.
pub const MCP_TIMEOUT: Duration = Duration::from_secs(60);
pub const MCP_PROGRAM_TIMEOUT: Duration = Duration::from_secs(120);
pub const MCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// For finding out what is at an address.
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_MCP_ANSWER: usize = 8 * 1024 * 1024;
/// New servers that are tried out at once.
pub const MAX_MCP_CHECKS: usize = 8;

/// What an app sends to a service or a tool.
pub const MAX_ARGUMENTS: usize = 8 * 1024 * 1024;
/// For a service to do something, to say what it can do, and to try a key.
pub const ACTION_TIMEOUT: Duration = Duration::from_secs(300);
pub const LIST_TIMEOUT: Duration = Duration::from_secs(60);
pub const CHECK_KEY_TIMEOUT: Duration = Duration::from_secs(30);
/// What it may answer, and a file that it makes, which is a third larger on its way.
pub const MAX_ACTION_ANSWER: usize = 32 * 1024 * 1024;
pub const MAX_MADE: usize = 20 * 1024 * 1024;
/// For making speech of text, and text of speech.
pub const SPEECH_TIMEOUT: Duration = Duration::from_secs(120);
/// Services that are used at once. Others wait.
pub const MAX_ACTIONS: usize = 32;
/// What each may say before somebody listens.
pub const MAX_ACTION_EVENTS: usize = 256;
/// For the program with their code to start, how long it stays when nobody uses
/// it, and after how many questions there is a new one.
pub const RUNNER_START: Duration = Duration::from_secs(30);
pub const RUNNER_IDLE: Duration = Duration::from_secs(5 * 60);
pub const RUNNER_CALLS: u64 = 2000;
/// Uses of services that admins can look at, the requests of each, and what is
/// kept of each service: how long it took, and what took longest.
pub const MAX_WATCHED: usize = 500;
pub const MAX_WATCHED_HTTP: usize = 20;
pub const MAX_WATCHED_TIMES: usize = 500;
pub const MAX_WATCHED_SLOW: usize = 20;

/// Requests that wait to be written down for admins, and the parts of one.
pub const MAX_SPANS: usize = 256;
pub const MAX_CHILDREN: usize = 100;
/// For whom more or less is written down.
pub const MAX_OVERRIDES: i64 = 1000;
/// A picture that a tool made for a project.
pub const MAX_PICTURE: usize = 16 * 1024 * 1024;
/// Browsers that wait to hear from NotebookLM.
pub const MAX_LISTENERS: usize = 512;

/// To build a project and copy it to where visitors reach it.
pub const DEPLOY_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The part of it that runs the code of the project.
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(600);
/// What is kept of what a build says, of its start and of its end.
pub const MAX_LOG: usize = 512 * 1024;
/// All files of a site.
pub const MAX_SITE: u64 = 2 << 30;
pub const MAX_SITE_FILES: usize = 100_000;
/// For the server of a published project to answer the first time.
pub const SERVER_START: Duration = Duration::from_secs(30);
pub const SERVER_CHECK: Duration = Duration::from_secs(30);
/// How often a server is started again before it stays stopped.
pub const MAX_RESTARTS: i64 = 5;
/// What such a server said, until it is cut.
pub const MAX_SERVER_LOG: u64 = 8 << 20;
/// For who follows that and reads slowly.
pub const LISTENER_TIMEOUT: Duration = Duration::from_secs(20);
pub const CADDY_TIMEOUT: Duration = Duration::from_secs(10);

/// For the server of a preview to start.
pub const RESTART_TIMEOUT: Duration = Duration::from_secs(60);
/// What is loaded to see how fast a page is.
pub const SPEED_TIMEOUT: Duration = Duration::from_secs(8);
pub const MAX_ASSETS: usize = 40;
pub const MAX_ASSET: usize = 10_000_000;
pub const SPEED_AT_ONCE: usize = 8;

/// Messages of a conversation that are shown at once.
pub const MAX_HISTORY: i64 = 2000;
/// Messages that wait for the AI, in a project.
pub const MAX_QUEUE: i64 = 100;
pub const SUGGESTION_TIMEOUT: Duration = Duration::from_secs(15);
/// Accounts whose models are remembered, and for how long.
pub const MAX_LISTED_ACCOUNTS: usize = 200;
pub const MODELS_AGE: Duration = Duration::from_secs(5 * 60);

/// Projects in which the AI works at once.
pub const MAX_TURNS: usize = 64;
/// How long the AI may work on a message.
pub const TURN_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// For a turn that was stopped to end, before the next message is refused.
pub const TURN_STOP: Duration = Duration::from_secs(10);
/// What the AI may say in a turn.
pub const MAX_TURN_SAID: usize = 2 * 1024 * 1024;
/// What is kept of a turn for browsers that come back. The oldest goes first.
pub const MAX_SHOWN: usize = 8 * 1024 * 1024;
pub const MAX_SHOWN_EVENTS: usize = 50_000;
/// How long after its end.
pub const SHOWN_AGE: Duration = Duration::from_secs(60);
/// For a tool, which may ask the user something.
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// What is written down about a turn.
pub const MAX_TRACED: usize = 4 * 1024 * 1024;
pub const MAX_TRACED_EVENTS: usize = 5000;
/// Messages for the other people in a project that wait for the WebSocket server.
pub const MAX_ROOM_WAITING: usize = 256;
pub const MAX_ROOM_MESSAGE: usize = 256 * 1024;
/// A message in the chat with its attachments.
pub const MAX_CHAT_BODY: usize = 20 * 1024 * 1024;

/// Characters of one attached document that the AI gets.
pub const MAX_ATTACHED: usize = 50_000;

/// Documents and pieces of code that are read at once, each by a process of its own.
pub const MAX_DOCUMENT_READERS: usize = 2;
pub const MAX_CODE_READERS: usize = 4;

/// What such a process may use, and say.
pub const MAX_APART_MEMORY: u64 = 1 << 30;
pub const MAX_APART: usize = 64 << 20;
pub const READER_TIMEOUT: Duration = Duration::from_secs(30);
pub const CODE_TIMEOUT: Duration = Duration::from_secs(10);

/// A part of a document, unpacked.
pub const MAX_UNPACKED: u64 = 64 << 20;

/// Sets of skills on disk that no turn has used for so long are deleted.
pub const SKILLS_AGE: Duration = Duration::from_secs(24 * 3600);

/// Code that is checked before it is written. More was generated by a program.
pub const MAX_CHECKED: usize = 512 * 1024;

/// That the AI asks or adds at once.
pub const MAX_QUESTIONS: usize = 4;
pub const MAX_PACKAGES: usize = 30;

/// For npm to add a package.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);

/// To see whether a preview works.
pub const MAX_PROBED: usize = 80;
pub const MAX_PROBES: usize = 8;
pub const MAX_PAGE: usize = 2 * 1024 * 1024;
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Servers of the Model Context Protocol in a turn of the AI: how many, how many
/// are connected to at once, for how long that may take, and their tools.
pub const MAX_TURN_SERVERS: usize = 50;
pub const MAX_OPENING: usize = 8;
pub const OPENING_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_TURN_TOOLS: usize = 1000;

/// Their tools are remembered for so long, and of so many.
pub const TOOLS_AGE: Duration = Duration::from_secs(10 * 60);
pub const MAX_KNOWN: usize = 200;
pub const MAX_KNOWN_SIZE: usize = 512 * 1024;

/// Tools that are tried out, to see what they answer.
pub const MAX_SAMPLED: usize = 60;
pub const SAMPLE_TIMEOUT: Duration = Duration::from_secs(15);
pub const SAMPLES_TIMEOUT: Duration = Duration::from_secs(45);
/// Characters about the answer of one.
pub const MAX_SHAPE: usize = 2200;

/// Questions of tools that wait for the user in a project, for how long, and how
/// often a tool may ask before it has to answer.
pub const MAX_ASKED: usize = 8;
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const MAX_ASKED_AGAIN: usize = 4;

/// Of an answer that is a list, the AI reads so many when it is long.
pub const MAX_READ: usize = 12_000;
pub const MAX_READ_ITEMS: usize = 25;

/// Bytes kept of each stream of a program that is kept apart.
pub const MAX_JAILED_OUTPUT: usize = 1 << 20;

/// Servers of projects: how many run at once, one for each port, how many
/// packages one may install on its own, and in how many files they are looked for.
pub const MAX_PREVIEWS: u16 = 101;
pub const MAX_TRIED: usize = 50;
pub const MAX_IMPORTING_FILES: usize = 5000;
/// Projects of which it is remembered what was tried, and for how long.
pub const MAX_TRYING: usize = 500;
pub const TRIED_AGE: Duration = Duration::from_secs(60 * 60);
/// For npm to install what a project needs, to add some packages, and to repair them.
pub const NEEDS_TIMEOUT: Duration = Duration::from_secs(240);
pub const ADD_TIMEOUT: Duration = Duration::from_secs(90);
pub const REPAIR_TIMEOUT: Duration = Duration::from_secs(120);
/// For giving the files of a project to another user.
pub const OWN_TIMEOUT: Duration = Duration::from_secs(120);
/// For a server to stop on its own.
pub const PREVIEW_STOP: Duration = Duration::from_secs(5);
/// How long a request waits for the server of its project to start.
pub const WAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a server that could not start is not started again for a page.
pub const FAILED_PAUSE: Duration = Duration::from_secs(3);
/// Of a page, that is searched for where to add something.
pub const MAX_SEARCHED_PAGE: usize = 64 * 1024;
/// Of an answer that says what is wrong with the code of a project.
pub const MAX_WRONG: usize = 1024 * 1024;

/// For the database of an app to open, which is made the first time, and to close.
pub const DATABASE_START: Duration = Duration::from_secs(30);
pub const DATABASE_STOP: Duration = Duration::from_secs(5);

/// Projects whose last events are kept, how many, and how many someone who
/// follows them may be behind.
pub const MAX_EVENT_PROJECTS: usize = 200;
pub const MAX_EVENTS: usize = 500;
pub const MAX_EVENTS_BEHIND: usize = 256;
/// A line of what a server says.
pub const MAX_LINE: usize = 8192;
/// What a workspace can have left out of its logs.
pub const MAX_FILTERS: i64 = 100;

pub const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
