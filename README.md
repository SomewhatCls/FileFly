# FileFly - a cross-platform, quad-paning file manager
<img width="1392" height="1026" alt="MicaDark" src="https://github.com/user-attachments/assets/22eb2677-2306-4994-bc13-e52630e6ce7e" />


## FileFly is now on Microsoft Store!
The Microsoft Store version features store-dependent automatic updates and a signed msix package, which avoids SmartScreen warnings. Get it here:

<a href="https://apps.microsoft.com/detail/9NNMFJCLVFBS" target="_blank"  rel="noopener noreferrer">
	<img src="https://get.microsoft.com/images/en-us%20dark.svg" width="200"/>
</a>

Microsoft Store versions of FileFly might be outdated, since they depend on a separate certification process by Microsoft.

## Table of contents

- [Project Background](#project-background)
- [Project Scope](#project-scope)
- [Current State](#current-state)
- [Feature Gallery](#feature-gallery)
- [Shortcuts and Syntax](#shortcuts-and-syntax)
- [Installation and Updating](#installation-and-updating)
- [Bug Reporting](#bug-reporting)
- [Planned Features](#planned-features)
- [Privacy](#privacy)
- [Re: Project Background and Quality](#re-project-background-and-quality)

## Project Background

I started working on this project for 4 reasons:
- I was tired of Windows Explorers lack of features and slow speed
- I was also not a fan of the proprietary nature of its superior Windows alternatives (File Pilot, Directory Opus etc.)
- I wanted to experience the capabilities of current chatbots in coding
- I wanted to familiarize myself with the Rust programming language

My take on each of these objectives (especially the use of AI) will be found at the [bottom](#re-project-background-and-quality) of this README.

## Project Scope

FileFly was born out of a deep disdain for Windows File Explorer's low directory loading speeds, high resource usage and lack of features which should be common place in modern file managers. In addition, I felt the need to start this project as current, high performance alternatives such as [File Pilot](https://filepilot.tech/), although deeply impressive, are closed-source and paid.

Thus, the goal for FileFly is to implement features I personally desire in Windows File Explorers while maintaining cross-compatibility with Linux systems, all the while being much less RAM intensive.

## Current State

FileFly is a WiP. However, I do daily drive it for a number of features:

### Search: 
In my Testing, FileFly searches through Windows directories about 1000x faster than Windows File Explorer. It also supports global (system wide) search

### Resources:
FileFly is significantly more resource-efficient than Windows File Explorer, making proper use of machine hardware without causing slowdowns, and being more careful with RAM usage. Where Windows File Explorer often single threads, or significantly throttles itself, FileFly makes proper use of multi-threaded machines.

### Paning: 
FileFly supports intelligent paning, with up to 4 directories being open at once. "Intelligent" here refers to the panes automatically being split along the shorter axis.

### Folder Sizes:
To obtain folder sizes in Windows File Explorer, one has to individually observe the properties of each folder. In addition, Windows takes a very long time to calculate them. On modern systems, this is unacceptable. Therefore, FileFly indexes folder sizes automatically and saves them in a compact binary format. Folder sizes are shown in the same Row as file sizes.
### WSL (Windows Subsystem for Linux):
WSL support is important to me for development. As such, FileFly correctly resolves WSL paths and loads them non-blocking.
### Git integration: 
FileFly shows your current local branch and allows you to checkout different local branches, should you not have unstaged changes for the current branch (This feature has to be turned on in the Settings).
### Quick access:
FileFly offers a customizable quick access list. You can pin folders AND files to it. It also supports the selection of custom folder icons.
### Right-click context menu:
FileFly supports many actions through a custom right click context menu. Those include file operations, as well as support for PeaZip and the use of customization options such as custom folder icons.
### Full UTF-8 support:
FileFly supports all UTF-8 names for files and folders.
### Trash bin:
FileFly allows access to the native OS trash bin via a sidebar button.
### Session persistence
FileFly opens the same tabs/panes as when you closed it.
### OS paste bin
On Windows, FileFly uses the Windows paste bin. This means you can copy files in another app and paste them into FileFly. You can also drag and drop files into and out of a FileFly window.
### And of course:
All common file operations, such as copy, paste, cut (move), delete, rename, drag to copy and multi-file operations. To prevent file loss and corruption, operations like cut (move) are implemented safely and if FileFly crashes, leftover temp files will be deleted.

### In addition, FileFly aims to offer many customization options:
- Custom window frame: FileFly draws a custom window frame with different window control buttons for GNOME, KDE and Windows. You can toggle this feature.
- Transparency effects: On Windows, FileFly supports the Mica and Acrylic effects. You can turn these off if you prefer.
- Accent colors: FileFly supports your system accent color on Windows, as well as custom accent colors on Windows and Linux.
- Compact mode: FileFly offers a compact GUI option in the Settings.
- A collapsible sidebar.
- An optional drag space in the tab area.
- Support for optional paning blur effects.
- Font size, accessibility scaling and date/time format options.

## Feature Gallery
### Paning
<img width="1392" height="1026" alt="Paning" src="https://github.com/user-attachments/assets/16ccc154-4fd7-414b-8e29-8189e27d5663" />
<br><br>
<img width="3440" height="1380" alt="4Way" src="https://github.com/user-attachments/assets/ed3cdd73-96ce-4406-8f16-32e37f21fd42" />


### Transparency

- #### Mica:
<img width="1392" height="1026" alt="LightMica" src="https://github.com/user-attachments/assets/98797b88-0b38-46ad-b59e-abfcad8ed280" />
<br><br>
<img width="1392" height="1026" alt="MicaDark" src="https://github.com/user-attachments/assets/f566260b-caac-49c3-b37d-ac5155c7b97e" />
<br><br>

- #### Acrylic:
<img width="1391" height="1026" alt="AcrylicLight" src="https://github.com/user-attachments/assets/f756959c-d71b-4168-b1ba-cf45ff562701" />
<br><br>
<img width="1391" height="1026" alt="AcrylicDark" src="https://github.com/user-attachments/assets/db681c38-244d-4657-a590-41419dbc8ca0" />
<br><br>

-  #### None:
<img width="1391" height="1026" alt="OpaqueLight" src="https://github.com/user-attachments/assets/1a432a70-471f-4ac0-ba9e-e718fd96a6c2" />
<br><br>
<img width="1391" height="1026" alt="OpaqueDark" src="https://github.com/user-attachments/assets/5381d93f-1062-407a-bad8-38a808136d9c" />

### Compact mode
<img width="1391" height="1026" alt="Compact" src="https://github.com/user-attachments/assets/4bb2c36e-4649-4bf6-835a-2ba15870410a" />

### Git integration
<img width="1391" height="1026" alt="Git" src="https://github.com/user-attachments/assets/0dd9fe75-edf7-46f6-9744-674118c9394c" />

### Context menu
<img width="1391" height="1026" alt="Context" src="https://github.com/user-attachments/assets/9fde986d-2028-463a-b5d7-995a6976fedc" />

### Trash bin
<img width="1391" height="1026" alt="Trash" src="https://github.com/user-attachments/assets/0056e310-b6e5-4d9a-9d99-af9126f90f1c" />

### File operations dialog
<img width="1391" height="1026" alt="FileOps1" src="https://github.com/user-attachments/assets/cf11a0a9-870e-4d88-a915-64b132104353" />
<br><br>
<img width="593" height="297" alt="FileOps2" src="https://github.com/user-attachments/assets/aa939590-c7f3-496f-97c7-111666640f35" />
<br><br>
<img width="582" height="626" alt="FileOps3" src="https://github.com/user-attachments/assets/73c4b27a-7344-45cb-b21c-47c28f6eeb5e" />

### Type-to-search
<img width="1391" height="1026" alt="Typetosearch" src="https://github.com/user-attachments/assets/de6e1254-f0a5-4fa8-90c4-563bff957c88" />

### Settings
<img width="1391" height="1026" alt="Settings" src="https://github.com/user-attachments/assets/607a4d30-5236-4920-abde-bb90fc0076ee" />

## Shortcuts and Syntax

### FileFly offers many shortcuts familiar from file explorer, along with some new ones:
- Ctrl + T: New tab
- Ctrl + W: Close tab or pane
- Ctrl + N: New Window
- Ctrl + C: Copy
- Ctrl + V: Paste
- Ctrl + X: Cut (behaves as copy in read only folders)
- Ctrl + F: Directory search
- Ctrl + G: System wide search
- Ctrl + S: Split the current active view into two panes
- Ctrl + Shift + N: New, empty folder
- Ctrl + Shift + F: New, empty and extension-less file
- Del: Delete selection (move to trash)
- Shift + Del: Permanent deletion
- F2: Rename selected file
- F5: Refresh view
- Alt+up-arrow: Go to parent directory
- Alt+back-arrow: Go back to the previous directory
- Alt+forward-arrow: Undo said back-arrow action

FileFly offers a specific Syntax as follows for its search:

*.ext

To find files with the given extension .ext.

## Installation and Updating
### Notes
FileFly is a free project. As such, I am not capable of paying to sign its executables. [Microsoft SmartScreen](https://en.wikipedia.org/wiki/Microsoft_SmartScreen) might show you a warning when executing FileFly or its installer. As FileFly is a public, fully open source project, it is up to you to trust it.
### Windows
#### Installation:
The easiest way to install FileFly is through the [Microsoft Store](https://apps.microsoft.com/detail/9nnmfjclvfbs). This provides you with a complete, signed install, avoiding Windows Defender from flagging the App as untrustworthy. It also automatically handles updating through its GUI. However, updates on Microsoft Store can appear delayed.

For the fastest updates, you can install FileFly through the GitHub [releases](https://github.com/SomewhatCls/FileFly/releases/latest/download/FileFlyInstaller.exe). This link leads you to the Installer. If you wish to download the portable instead, click [here](https://github.com/SomewhatCls/FileFly/releases/latest/download/FileFly.exe). If using the installer, simply follow its steps. 

To uninstall a non-portable FIleFly installation, use the Windows provided apps management feature or use the uninstaller, which is in the same location as where FileFly was installed.

#### Updating:
To update FileFly, simply download the newest installer. This can be done from here, or by pressing the "check" button in the update section of FileFly's settings. If an update was found, FileFly will then offer you a "Download" button, which will download the newest installer release from this github page. You will then have to execute said installer.

With a portable version, said check button will still download the newest Installer. Beware of this.

If you are using the Microsoft Store version, FileFly will be updated through it, and the settings section will not have a check for updates button.

### Linux
#### Installation:
On Linux, FileFly is distributed as an AppImage. That means it will come with the necessary .desktop file, executable and App icon. However, you will have to unpack the AppImage and put these files in the appropriate locations if you wish to use them. Otherwise, You can also directly execute the AppImage by making it executable with the following command:

```bash
chmod a+x FileFly.AppImage
```
If you then wish to unpack it to access the files mentioned above, execute the following command:

```bash
./FileFly.AppImage --appimage-extract
```
The mentioned files will then be in a folder called "squashfs-root". From there, follow typical instructions for the use of .desktop entries.

If you can't see an AppImage in the newest release: Releases on Linux might be delayed, as I separately test the App in a Linux testing environment before publishing it.

#### Updating:
To update FileFly, simply download the newest AppImage. This can be done from here, or by pressing the "check" button in the update section of FileFly's settings. If an update was found, FileFly will then offer you a "Download" button, which will download the newest AppImage release from this github page. If updating a proper installation using a .desktop file, replace all extracted files. It is generally not necessary to replace the .desktop file, as it simply needs to point to your executable binary's location. However, it doesn't harm the app to do so.

## Bug Reporting

#### To report bugs, please visit the [issues section](https://github.com/SomewhatCls/FileFly/issues) of this GitHub page. If the bug you are encountering doesn't appear there, feel free to add a new issue.

## Planned Features

#### For information on planned updates, please visit the [issues section](https://github.com/SomewhatCls/FileFly/issues). Your request could already be listed there. If it isn't, feel free to create a new issue.

## Privacy
FileFly does NOT collect telemetry. FileFly does NOT share user data.

FileFly does save the following information on your device ONLY:
- Folder sizes (To display them in the file table)
- FileFly user settings
- Information about its session, to open the same tabs and to open the window at the same size as before.

In addition, FileFly will contact the Internet ONLY if you decide to check for updates. It is otherwise completely offline.

## Re: Project Background and Quality
A short preamble; At its current state, I believe this project has already proven both much faster and more efficient than Windows File Explorer, achieving results similar enough to those of proprietary projects such as File Pilot while being open source. At the same time, I find it file operation safe and stable enough to use it in my own daily use. However, this code was not written by an expert or a professional, but by a student.

I have long held that chatbots supplied me with insufficient code in languages I am well versed in. Although I am thoroughly impressed by Claude's ability to write absurdly more complex and functional code than previous chatbots I have tried in other years, I did not pay for access to it (which also means it does not have access to my code base). As such, this code has been increasingly written by me and my likely lacking Rust abilities. Nonetheless, the 10 or so minutes a day I get to use Claude for free are still highly useful in understanding the various crate APIs I implement. As such, while I am impressed by Claude's capabilities and while this project has achieved a much more performant and efficient result than the Windows File Explorer, current feature progress is affected by my Rust abilities.
