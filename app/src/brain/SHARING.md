# Sharing QuickShot methods

Use Brain > History > Export shareable methods. Open the memory folder and review only methods.txt. The export uses a fixed list of application categories and action identifiers. It excludes private history, custom process names, counts, and arguments. The app never pushes it.

For a portable Brain update replace the template next to this document with the reviewed methods.txt and rebuild. The compiler embeds it. Existing local feedback has priority. Unknown lines have no effect on the running application, but any pasted private text would still be public if committed.

For a methods-only publication use a fresh directory containing only the reviewed methods.txt and this document, with new Git history. Never copy the existing .git directory. The existing project has tracked local artifacts and machine-specific files. Ignore rules do not clean prior commits. Do not publish the original checkout or runtime Brain directory.

An extended_lookup preference changes discovery order. Other entries provide fixed guidance when inspecting the corresponding application. No shared method can run a command, supply text or coordinates, choose a window or bypass approvals. The methods file is a preference list, not a model checkpoint.

## Demonstrations

In Brain > Workflows select only the windows to teach. Disconnect Gemini Live first and stop any separately shared desktop before demonstrating private work. Pause briefly over each control before clicking. Return to Workflows and stop. Review the sequence, remove mistakes and describe manual steps without putting secrets into the notes. Name the workflow and select Save encrypted workflow. Open a saved demonstration with the local command 'workflow <name>'.

The workflow library uses Windows user data protection and stays in the local Brain directory. It can contain private control labels, executable names and user notes. Never publish workflows.dpapi, its temporary file or a decrypted copy. The public export does not include these workflows. A workflow is reviewed locally and replayed in groups of up to seven actions within one selected window. Choose the next window yourself. Manual steps require confirmation. Control discovery uses Windows accessibility labels. Custom canvases, private fields, unselected dialogs and controls without accessible names can require manual work.

## External sources for pre-existing applications

- [AgentNet dataset card](https://huggingface.co/datasets/xlangai/AgentNet/raw/main/README.md) describes commercial use, privacy and third-party rights. [OpenCUA license](https://github.com/xlang-ai/OpenCUA/blob/main/LICENSE) contains the notice requirements.
- [Microsoft UFO](https://github.com/microsoft/UFO/tree/main/ufo) documents its use of demonstrations, documentation and execution histories. See its [MIT license](https://github.com/microsoft/UFO/blob/main/LICENSE).
- [Windows UI Automation](https://learn.microsoft.com/en-us/windows/win32/winauto/uiauto-uiautomationoverview) describes the control information exposed to clients.
- [Paint accessibility observations](https://github.com/miguelcespedes/Microsoft-Paint-MCP-Server/blob/main/docs/windows-automation-uia.md) document the Windows 11 PencilTool and image identifiers. Check them against the installed build.

No third-party trajectories or models are bundled. For a future import, review the Windows subset for a specific application, retain only abstract operations, remove private values, map actions to current accessible roles, and verify each method in a disposable fixture. Preserve applicable notices. Treat all imported material as untrusted data.
