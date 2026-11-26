; SpecTerm Official Windows Installer Script (Inno Setup 6)
; Compiles into: release\SpecTerm-Setup.exe

#define MyAppName "SpecTerm"
#define MyAppVersion "1.0.0"
#define MyAppPublisher "SpecTerm"
#define MyAppExeName "specterm.exe"

[Setup]
AppId={{5D4C9E21-7A3B-4F82-B106-3E9D2A7C8F14}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppName}
DisableDirPage=no
DefaultGroupName={#MyAppName}
AllowNoIcons=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir=..\release
OutputBaseFilename=SpecTerm-Setup
SetupIconFile=setup-icon.ico
WizardSmallImageFile=wizard-small.bmp
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/fast
SolidCompression=yes
WizardStyle=modern
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "contextmenu"; Description: "Add ""Open in SpecTerm"" to Windows Explorer right-click menu"; GroupDescription: "Windows Integration:"
Name: "desktopicon"; Description: "Create a Desktop shortcut"; GroupDescription: "Shortcuts:"

[Files]
Source: "..\release\_installer_stage\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Registry]
; Explorer folder background right-click -> "Open in SpecTerm" (cleaned automatically on uninstall)
Root: HKCU; Subkey: "Software\Classes\Directory\Background\shell\SpecTerm"; ValueType: string; ValueName: ""; ValueData: "Open in SpecTerm"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\Background\shell\SpecTerm"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExeName}"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\Background\shell\SpecTerm\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" --cwd ""%V"""; Tasks: contextmenu; Flags: uninsdeletekey

; Explorer folder item right-click -> "Open in SpecTerm" (cleaned automatically on uninstall)
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SpecTerm"; ValueType: string; ValueName: ""; ValueData: "Open in SpecTerm"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SpecTerm"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\{#MyAppExeName}"; Tasks: contextmenu; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\Directory\shell\SpecTerm\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" --cwd ""%1"""; Tasks: contextmenu; Flags: uninsdeletekey

[Run]
; Persist the user's chosen symbol-header username cleanly into SpecTerm's config.json
Filename: "{app}\{#MyAppExeName}"; Parameters: "--set-prompt-name ""{code:GetPromptName}"""; Flags: runhidden waituntilterminated
Filename: "{app}\{#MyAppExeName}"; Description: "Launch {#MyAppName}"; Flags: nowait postinstall skipifsilent

[Code]
var
  PromptPage: TWizardPage;
  PromptEdit: TNewEdit;
  PreviewHeaderLabel: TLabel;
  CounterLabel: TLabel;
  StatusLabel: TLabel;
  ChosenPromptName: String;

function IsValidPromptChar(C: Char): Boolean;
begin
  Result :=
    ((C >= 'A') and (C <= 'Z')) or
    ((C >= 'a') and (C <= 'z')) or
    ((C >= '0') and (C <= '9')) or
    (C = '_');
end;

function SanitizeInitialName(S: String): String;
var
  I: Integer;
  C: Char;
  OutStr: String;
  PrevUnderscore: Boolean;
begin
  OutStr := '';
  PrevUnderscore := False;
  S := Trim(S);
  for I := 1 to Length(S) do
  begin
    C := S[I];
    if ((C >= 'A') and (C <= 'Z')) or ((C >= 'a') and (C <= 'z')) or ((C >= '0') and (C <= '9')) then
    begin
      OutStr := OutStr + C;
      PrevUnderscore := False;
    end
    else if (C = '_') or (C = ' ') or (C = '-') then
    begin
      if (Length(OutStr) > 0) and (not PrevUnderscore) then
      begin
        OutStr := OutStr + '_';
        PrevUnderscore := True;
      end;
    end;
    if Length(OutStr) >= 16 then
      Break;
  end;
  while (Length(OutStr) > 0) and (OutStr[Length(OutStr)] = '_') do
    Delete(OutStr, Length(OutStr), 1);
  if OutStr = '' then
    OutStr := 'SPECTRE';
  Result := OutStr;
end;

function ValidatePromptName(S: String; var ErrMsg: String): Boolean;
var
  I: Integer;
  HasAlnum: Boolean;
begin
  Result := False;
  if Length(S) = 0 then
  begin
    ErrMsg := 'Enter a username (1-16 chars).';
    Exit;
  end;
  if Length(S) > 16 then
  begin
    ErrMsg := 'Maximum 16 characters allowed.';
    Exit;
  end;
  HasAlnum := False;
  for I := 1 to Length(S) do
  begin
    if S[I] = ' ' then
    begin
      ErrMsg := 'No spaces allowed - use "_" instead.';
      Exit;
    end;
    if not IsValidPromptChar(S[I]) then
    begin
      ErrMsg := 'Only letters, numbers, and "_" are allowed.';
      Exit;
    end;
    if S[I] <> '_' then
      HasAlnum := True;
  end;
  if not HasAlnum then
  begin
    ErrMsg := 'Include at least one letter or number.';
    Exit;
  end;
  ErrMsg := '';
  Result := True;
end;

procedure UpdatePromptPreview;
var
  Cur: String;
  Err: String;
  Shown: String;
begin
  Cur := PromptEdit.Text;
  Shown := Cur;
  if Shown = '' then
    Shown := 'YOUR_NAME';
  PreviewHeaderLabel.Caption :=
    '' + #$250F + #$2501 + #$25E4 + 'SPECTRE' + #$25C0 + #$2500 + #$27E8 + 'User' + #$24C8 + Shown + #$27E9 + #$2500 + '(~/SpecTerm)';
  CounterLabel.Caption := Format('%d / 16', [Length(Cur)]);
  if ValidatePromptName(Cur, Err) then
  begin
    StatusLabel.Caption := '';
  end
  else
  begin
    StatusLabel.Caption := Err;
  end;
end;

procedure PromptEditChange(Sender: TObject);
begin
  UpdatePromptPreview;
end;

procedure InitializeWizard;
var
  SizeNoteLabel: TLabel;
  InputLabel: TLabel;
  PreviewCaption: TLabel;
  PreviewPanel: TPanel;
  PreviewSpineLabel: TLabel;
  ParamName: String;
  DefaultName: String;
begin
  // Short friendly note on Select Destination page explaining why disk size includes Git Bash
  SizeNoteLabel := TLabel.Create(WizardForm.SelectDirPage);
  SizeNoteLabel.Parent := WizardForm.SelectDirPage;
  SizeNoteLabel.AutoSize := False;
  SizeNoteLabel.WordWrap := True;
  SizeNoteLabel.Left := WizardForm.DiskSpaceLabel.Left;
  SizeNoteLabel.Width := WizardForm.DiskSpaceLabel.Width;
  SizeNoteLabel.Height := ScaleY(36);
  SizeNoteLabel.Top := WizardForm.DiskSpaceLabel.Top - ScaleY(44);
  SizeNoteLabel.Anchors := [akLeft, akRight, akBottom];
  SizeNoteLabel.Font.Color := clGrayText;
  SizeNoteLabel.Caption :=
    'Note: SpecTerm itself is super lightweight (~6 MB), but we ship a Git Bash engine inside so SpecTerm works right out of the box.';

  ParamName := ExpandConstant('{param:PROMPTNAME|}');
  if ParamName <> '' then
    DefaultName := SanitizeInitialName(ParamName)
  else
  begin
    DefaultName := SanitizeInitialName(ExpandConstant('{username}'));
    if (CompareText(DefaultName, 'User') = 0) or
       (CompareText(DefaultName, 'Admin') = 0) or
       (CompareText(DefaultName, 'Administrator') = 0) then
      DefaultName := 'SPECTRE';
  end;
  ChosenPromptName := DefaultName;

  PromptPage := CreateCustomPage(
    wpSelectDir,
    'Symbol Header',
    'Set your prompt username (letters, numbers, "_", max 16 chars).'
  );

  InputLabel := TLabel.Create(PromptPage);
  InputLabel.Parent := PromptPage.Surface;
  InputLabel.Left := 0;
  InputLabel.Top := ScaleY(10);
  InputLabel.Caption := 'Username';
  InputLabel.Font.Style := [fsBold];

  PromptEdit := TNewEdit.Create(PromptPage);
  PromptEdit.Parent := PromptPage.Surface;
  PromptEdit.Left := 0;
  PromptEdit.Top := ScaleY(32);
  PromptEdit.Width := ScaleX(230);
  PromptEdit.MaxLength := 16;
  PromptEdit.Text := DefaultName;
  PromptEdit.OnChange := @PromptEditChange;

  CounterLabel := TLabel.Create(PromptPage);
  CounterLabel.Parent := PromptPage.Surface;
  CounterLabel.Left := PromptEdit.Left + PromptEdit.Width + ScaleX(12);
  CounterLabel.Top := PromptEdit.Top + ScaleY(4);
  CounterLabel.Font.Color := clGrayText;

  StatusLabel := TLabel.Create(PromptPage);
  StatusLabel.Parent := PromptPage.Surface;
  StatusLabel.AutoSize := False;
  StatusLabel.WordWrap := False;
  StatusLabel.Left := 0;
  StatusLabel.Top := PromptEdit.Top + PromptEdit.Height + ScaleY(6);
  StatusLabel.Width := PromptPage.SurfaceWidth;
  StatusLabel.Height := ScaleY(18);
  StatusLabel.Font.Color := $004040D8;
  StatusLabel.Caption := '';

  PreviewCaption := TLabel.Create(PromptPage);
  PreviewCaption.Parent := PromptPage.Surface;
  PreviewCaption.Left := 0;
  PreviewCaption.Top := ScaleY(92);
  PreviewCaption.Caption := 'Preview';
  PreviewCaption.Font.Color := clGrayText;

  // Mini dark SpecTerm terminal card (#181A1E -> Delphi BGR $001E1A18)
  PreviewPanel := TPanel.Create(PromptPage);
  PreviewPanel.Parent := PromptPage.Surface;
  PreviewPanel.Left := 0;
  PreviewPanel.Top := ScaleY(112);
  PreviewPanel.Width := PromptPage.SurfaceWidth;
  PreviewPanel.Height := ScaleY(66);
  PreviewPanel.BevelOuter := bvNone;
  PreviewPanel.ParentBackground := False;
  PreviewPanel.Color := $001E1A18;

  PreviewHeaderLabel := TLabel.Create(PromptPage);
  PreviewHeaderLabel.Parent := PreviewPanel;
  PreviewHeaderLabel.AutoSize := False;
  PreviewHeaderLabel.WordWrap := False;
  PreviewHeaderLabel.Left := ScaleX(14);
  PreviewHeaderLabel.Top := ScaleY(14);
  PreviewHeaderLabel.Width := PreviewPanel.Width - ScaleX(28);
  PreviewHeaderLabel.Height := ScaleY(20);
  PreviewHeaderLabel.Font.Name := 'Consolas';
  PreviewHeaderLabel.Font.Size := 10;
  PreviewHeaderLabel.Font.Style := [fsBold];
  PreviewHeaderLabel.Font.Color := $00AA855B; // #5B85AA SpecTerm slate blue

  PreviewSpineLabel := TLabel.Create(PromptPage);
  PreviewSpineLabel.Parent := PreviewPanel;
  PreviewSpineLabel.AutoSize := False;
  PreviewSpineLabel.WordWrap := False;
  PreviewSpineLabel.Left := ScaleX(14);
  PreviewSpineLabel.Top := ScaleY(36);
  PreviewSpineLabel.Width := ScaleX(120);
  PreviewSpineLabel.Height := ScaleY(20);
  PreviewSpineLabel.Font.Name := 'Consolas';
  PreviewSpineLabel.Font.Size := 10;
  PreviewSpineLabel.Font.Style := [fsBold];
  PreviewSpineLabel.Font.Color := $00D0D5DD;
  PreviewSpineLabel.Caption := '' + #$2517 + #$2501 + '$ _';

  UpdatePromptPreview;
end;

function NextButtonClick(CurPageID: Integer): Boolean;
var
  Err: String;
begin
  Result := True;
  if CurPageID = PromptPage.ID then
  begin
    if not ValidatePromptName(PromptEdit.Text, Err) then
    begin
      MsgBox(Err, mbError, MB_OK);
      WizardForm.ActiveControl := PromptEdit;
      Result := False;
    end
    else
      ChosenPromptName := PromptEdit.Text;
  end;
end;

function GetPromptName(Param: String): String;
begin
  if (PromptEdit <> nil) and (PromptEdit.Text <> '') then
    Result := SanitizeInitialName(PromptEdit.Text)
  else
    Result := ChosenPromptName;
end;
