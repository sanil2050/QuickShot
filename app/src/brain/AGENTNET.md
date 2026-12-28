# Windows workflow references

QuickShot embeds 69 selected, manually rewritten task guides for 27 Windows applications (60 from OpenCUA AgentNet plus 9 QuickShot generic guides for custom-rendered / non-UIA surfaces, browser search/scrolling/selection/copy/drag workflows, and window fit/resize/snap management). No dataset download, model, vector store, GPU or Python process is needed at runtime. The guide index is initialized on first lookup. Results are ranked by title and alias overlap. One weak match or a tie cannot supply model guidance. A single matching reference can accompany a validated foreground inspection in Gemini Live, or an explicitly app-specific Brain question. The model still has to inspect and validate its controls. Guide text never goes through the action parser.

Use Brain → AgentNet or enter 'guide Excel pivot table'. Choose Adapt as manual checklist to make an editable private copy. Use Workflows to teach a control sequence. The guide itself never runs. Custom workflow search uses local names, app identifiers and accessible control labels. Confirmed results and corrections adjust ranking. Saving changed steps starts a new feedback history. Search 'workflow <task>' to review a match. Local commands have priority over bare saved workflow names.

## Provenance

The source is the [OpenCUA AgentNet dataset](https://huggingface.co/datasets/xlangai/AgentNet/tree/d76ee50a63fad81cfdbe576416757d7c2091ed50) by the OpenCUA authors. Its MIT notice is in AGENTNET-LICENSE.txt and displayed in Brain. Preserve the notice in distributions. Review the [dataset conditions](https://huggingface.co/datasets/xlangai/AgentNet/blob/d76ee50a63fad81cfdbe576416757d7c2091ed50/README.md) before expanding or redistributing.

The import joined meta_data_merged.jsonl to agentnet_win_mac_18k.jsonl by task ID. It retained Windows records with one listed app, a completed task flag, alignment at least 8, efficiency at least 6 and three or more recorded entries. There were 4,768 distinct candidate IDs. These flags are dataset labels and do not independently establish task success.

The shipped selection distills useful parts of the recorded actions into generic task descriptions. Mistakes, repeated clicks, arbitrary text, screen positions, site accounts and filenames are omitted. Some examples stop before consequential changes. A guide can describe a portion of a longer demonstration. The original media and raw actions are not included.

Each line of agentnet.txt has six pipe-delimited fields in order. They are the application key, display title, discovery keywords, ordered steps separated by semicolons, first 20 lowercase hex characters of SHA-256 over the UTF-8 task ID, and source trajectory entry count. The ID is for provenance and is never an action. To audit a guide, compute the same identifier for matching Windows metadata, then inspect the corresponding trajectory. Never execute code from demonstrations.

[Microsoft UFO](https://github.com/microsoft/UFO/tree/main/ufo) informed the separation of app-specific retrieval, personal demonstrations and feedback. No UFO runtime or source dependency is required.

## Privacy and limits

Only the public guide is attached to a model request by this lookup. The custom workflow library, ratings, notes and labels remain encrypted locally. Existing Gemini screen sharing, UI inspection, optional Brain history sharing and Mem0 settings are separate. Disconnect Live and stop other screen sharing before opening private workflows. Never publish workflow files or raw logs. The personal library and public guide index are separate from the portable methods export. Before publishing, review tracked artifacts and Git history as described in SHARING.md.
