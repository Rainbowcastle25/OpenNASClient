import Photos
import SwiftUI
import UIKit

private enum Destination: String, CaseIterable, Identifiable {
    case files = "Files"
    case photos = "Photos backup"
    case backup = "Backup & Restore"
    case connection = "Connection"

    var id: Self { self }
    var icon: String {
        switch self {
        case .files: return "folder"
        case .photos: return "photo.on.rectangle"
        case .backup: return "externaldrive.badge.checkmark"
        case .connection: return "network"
        }
    }

    var label: some View { Label(rawValue, systemImage: icon) }
}

private enum WorkspaceRoute: Hashable {
    case destination(Destination)
    case folder(FfiDirectoryEntry)
    case file(FfiDirectoryEntry)
}

struct WorkspaceView: View {
    let model: WorkspaceModel
    @State private var destination: Destination? = .files
    @State private var folders: [FfiDirectoryEntry] = []
    @State private var inspected: FfiDirectoryEntry?
    @State private var path: [WorkspaceRoute] = []

    var body: some View {
        Group {
            if UIDevice.current.userInterfaceIdiom == .pad {
                split
            } else {
                stack
            }
        }
        .onChange(of: model.account?.id) { previous, _ in
            guard previous != nil else { return }
            folders = []
            inspected = nil
            if path.last == .destination(.connection) { path = [.destination(.connection)] }
        }
        .alert("OpenNAS", isPresented: Binding(
            get: { model.message != nil },
            set: { if !$0 { model.message = nil } }
        )) {
            Button("OK") { model.message = nil }
        } message: {
            Text(model.message ?? "")
        }
    }

    private var split: some View {
        NavigationSplitView {
            List(selection: $destination) {
                Section("Library") {
                    Destination.files.label.tag(Destination.files)
                    Destination.photos.label.tag(Destination.photos)
                }
                Section("Manage NAS") {
                    Destination.backup.label.tag(Destination.backup)
                    Destination.connection.label.tag(Destination.connection)
                }
            }
            .navigationTitle("OpenNAS")
        } content: {
            switch destination {
            case .files:
                folderList(folders.last) { entry in
                    if entry.directory {
                        folders.append(entry)
                        inspected = nil
                    } else {
                        inspected = entry
                    }
                }
                .toolbar {
                    if !folders.isEmpty {
                        Menu {
                            Button("Root") { folders = []; inspected = nil }
                            ForEach(Array(folders.enumerated()), id: \.offset) { index, folder in
                                Button(folder.name) {
                                    folders = Array(folders.prefix(index + 1))
                                    inspected = nil
                                }
                            }
                        } label: {
                            Label("Folder path", systemImage: "point.3.connected.trianglepath.dotted")
                        }
                        .accessibilityLabel("Folder path")
                    }
                }
            case .photos: PhotosBackupView(model: model)
            case .backup: VerifiedBackupsView(model: model).id(model.account?.id)
            case .connection: ConnectionView(model: model)
            case nil: ContentUnavailableView("Select a destination", systemImage: "sidebar.left")
            }
        } detail: {
            if destination == .files, let inspected {
                FileInspector(file: inspected) { destination = .backup }
            } else {
                ContentUnavailableView("File inspector", systemImage: "doc")
            }
        }
    }

    private var stack: some View {
        NavigationStack(path: $path) {
            List {
                Section("Library") {
                    link(.files)
                    link(.photos)
                }
                Section("Manage NAS") {
                    link(.backup)
                    link(.connection)
                }
            }
            .navigationTitle("OpenNAS")
            .navigationDestination(for: WorkspaceRoute.self) { route in
                switch route {
                case .destination(.files):
                    folderList(nil, open: openInStack)
                case .destination(.photos):
                    PhotosBackupView(model: model)
                case .destination(.backup):
                    VerifiedBackupsView(model: model).id(model.account?.id)
                case .destination(.connection):
                    ConnectionView(model: model)
                case .folder(let folder):
                    folderList(folder, open: openInStack)
                case .file(let file):
                    FileInspector(file: file) { path = [.destination(.backup)] }
                }
            }
        }
    }

    private func link(_ destination: Destination) -> some View {
        NavigationLink(value: WorkspaceRoute.destination(destination)) { destination.label }
    }

    private func openInStack(_ entry: FfiDirectoryEntry) {
        path.append(entry.directory ? .folder(entry) : .file(entry))
    }

    private func folderList(_ folder: FfiDirectoryEntry?, open: @escaping (FfiDirectoryEntry) -> Void) -> some View {
        Group {
            if let engine = model.engine {
                FolderList(engine: engine, folder: folder, open: open)
            } else {
                ContentUnavailableView {
                    Label("Connect your NAS", systemImage: "network")
                } actions: {
                    Button("Connection") {
                        if UIDevice.current.userInterfaceIdiom == .pad { destination = .connection }
                        else { path.append(.destination(.connection)) }
                    }
                    .buttonStyle(.borderedProminent)
                }
            }
        }
        .navigationTitle(folder?.name ?? "Files")
    }
}

private struct FolderList: View {
    let engine: MobileEngine
    let folder: FfiDirectoryEntry?
    let open: (FfiDirectoryEntry) -> Void

    @State private var listing: FfiDirectoryListing?
    @State private var search = ""
    @State private var loadFailed = false
    @State private var queryID = UUID()

    private var entries: [FfiDirectoryEntry] {
        let entries = listing?.entries ?? []
        return search.isEmpty ? entries : entries.filter { $0.name.localizedCaseInsensitiveContains(search) }
    }

    var body: some View {
        List {
            if let listing, listing.truncated || listing.skippedInvalid > 0 {
                Label("Some entries could not be listed", systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.secondary)
            }
            ForEach(entries, id: \.href) { entry in
                Button { open(entry) } label: {
                    HStack {
                        Label(entry.name, systemImage: entry.directory ? "folder" : "doc")
                            .frame(maxWidth: .infinity, alignment: .leading)
                        if let bytes = entry.bytes, !entry.directory {
                            Text(fileSize(bytes)).foregroundStyle(.secondary)
                        }
                        Image(systemName: "chevron.forward")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .accessibilityHidden(true)
                    }
                    .frame(minHeight: 44)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityHint(entry.directory ? "Opens folder" : "Opens inspector")
            }
        }
        .overlay {
            if entries.isEmpty {
                if loadFailed {
                    ContentUnavailableView {
                        Label("Couldn’t open this folder", systemImage: "exclamationmark.triangle")
                    } actions: {
                        Button("Retry") { queryID = UUID() }
                    }
                } else if listing == nil {
                    ProgressView("Loading folder")
                } else if search.isEmpty {
                    ContentUnavailableView("Empty folder", systemImage: "folder")
                } else {
                    ContentUnavailableView.search(text: search)
                }
            }
        }
        .searchable(text: $search, prompt: "Search this folder")
        .task(id: LoadKey(folder: folder?.href, request: queryID, engine: ObjectIdentifier(engine))) {
            await load()
        }
        .refreshable { await load() }
    }

    private struct LoadKey: Equatable {
        let folder: String?
        let request: UUID
        let engine: ObjectIdentifier
    }

    @MainActor
    private func load() async {
        loadFailed = false
        listing = nil
        do {
            let result = try await engine.browse(href: folder?.href)
            try Task.checkCancellation()
            listing = result
        } catch {
            if !Task.isCancelled { loadFailed = true }
        }
    }
}

private struct FileInspector: View {
    let file: FfiDirectoryEntry
    let findBackups: () -> Void

    var body: some View {
        List {
            LabeledContent("Path", value: file.path)
            if let bytes = file.bytes { LabeledContent("Size", value: fileSize(bytes)) }
            if let modified = file.modifiedAt {
                LabeledContent("Modified", value: Date(timeIntervalSince1970: Double(modified)).formatted())
            }
            Button("Find verified backups", systemImage: "magnifyingglass", action: findBackups)
        }
        .navigationTitle(file.name)
    }
}

private struct ConnectionView: View {
    let model: WorkspaceModel
    @State private var address = ""
    @State private var username = ""
    @State private var password = ""

    var body: some View {
        Form {
            Section {
                if let destination = model.destination {
                    LabeledContent("WebDAV collection", value: destination.endpoint.absoluteString)
                } else {
                    TextField("HTTPS WebDAV collection", text: $address)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .accessibilityLabel("HTTPS WebDAV collection")
                }
                TextField("Username", text: $username)
                    .textContentType(.username)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                SecureField("Password", text: $password)
                    .textContentType(.password)
            }
            Button(model.destination == nil ? "Connect" : "Update credentials") {
                Task {
                    let endpoint = model.destination?.endpoint.absoluteString ?? address
                    if await model.connect(address: endpoint, username: username, password: password) {
                        password = ""
                        username = ""
                    }
                }
            }
            .disabled(model.working || username.isEmpty || password.isEmpty || (model.destination == nil && address.isEmpty))
        }
        .navigationTitle("Connection")
        .onDisappear { password = "" }
    }
}

private struct PhotosBackupView: View {
    let model: WorkspaceModel
    @Environment(\.openURL) private var openURL

    var body: some View {
        List {
            Section("Photo library") {
                LabeledContent("Access", value: permissionLabel)
                switch model.permission {
                case .notDetermined:
                    Button("Allow Photos access") { Task { await model.requestPhotosAccess() } }
                case .denied, .limited:
                    Button("Open Photos settings", systemImage: "gear") {
                        if let url = URL(string: UIApplication.openSettingsURLString) { openURL(url) }
                    }
                default: EmptyView()
                }
                if model.unreadable > 0 {
                    LabeledContent("Resources that couldn’t be scanned", value: model.unreadable.formatted())
                }
            }
            Section("Backup activity") {
                if let status = model.status {
                    ForEach(BackupStatus.State.allCases) { state in
                        let count = state == .verified ? status.backedUp : status.count(state)
                        LabeledContent(state.label, value: count.formatted())
                            .monospacedDigit()
                    }
                    if let pause = status.pauseMessage {
                        Label(pause, systemImage: "pause.circle")
                    }
                } else {
                    Label("Connect your NAS", systemImage: "network")
                }
                if model.working { ProgressView("Working") }
                Button(model.queueEnabled ? "Scan library" : "Run backup", systemImage: "play") { model.run() }
                    .disabled(model.working || !model.canReadPhotos || model.engine == nil)
                if model.queueEnabled {
                    Button("Pause backup queue", systemImage: "pause") { model.pause() }
                }
            }
        }
        .navigationTitle("Photos backup")
        .refreshable { await model.activate() }
    }

    private var permissionLabel: String {
        switch model.permission {
        case .authorized: return "Full library"
        case .limited: return "Selected photos"
        case .notDetermined: return "Permission required"
        case .denied: return "Denied"
        case .restricted: return "Restricted"
        @unknown default: return "Unavailable"
        }
    }
}

private struct VerifiedBackupsView: View {
    let model: WorkspaceModel
    @State private var items: [FfiWorkspaceItem] = []
    @State private var offset: UInt32 = 0
    @State private var restoring: String?
    @State private var restored: String?

    var body: some View {
        List {
            if items.isEmpty {
                ContentUnavailableView("No verified backups", systemImage: "externaldrive.badge.checkmark")
            }
            ForEach(items, id: \.id) { item in
                VStack(alignment: .leading, spacing: 6) {
                    Text(item.path)
                    Text(fileSize(item.bytes)).foregroundStyle(.secondary)
                    if let date = item.verifiedAt {
                        LabeledContent("Verified", value: Date(timeIntervalSince1970: Double(date)).formatted())
                            .font(.subheadline)
                    }
                    if let resource = metadata(for: item), PhotoRestore.canImport(resource) {
                        if restoring == item.id { ProgressView("Restoring") }
                        else if restored == item.id { Label("Restored to Photos", systemImage: "checkmark") }
                        else {
                            Button("Restore to Photos", systemImage: "square.and.arrow.down") {
                                Task { await restore(item, resource: resource) }
                            }
                            .disabled(restoring != nil)
                            .accessibilityHint(item.path)
                        }
                    }
                }
            }
            if offset > 0 { Button("Previous") { offset -= 100 } }
            if items.count == 100 { Button("Next") { offset += 100 } }
        }
        .navigationTitle("Backup & Restore")
        .task(id: RefreshKey(offset: offset, engine: model.engine.map(ObjectIdentifier.init))) { await load() }
        .refreshable { await load() }
    }

    private struct RefreshKey: Equatable {
        let offset: UInt32
        let engine: ObjectIdentifier?
    }

    private func load() async {
        guard let engine = model.engine else { items = []; return }
        do {
            let requestedOffset = offset
            let result = try await engine.verifiedItems(offset: requestedOffset)
            try Task.checkCancellation()
            if offset == requestedOffset { items = result }
        } catch {
            if !Task.isCancelled { model.message = WorkspaceModel.safeMessage(error) }
        }
    }

    private func metadata(for item: FfiWorkspaceItem) -> PhotoResource? {
        guard let id = UUID(uuidString: item.id), let account = model.account,
              let storage = try? SharedStorage().forAccount(account.id) else { return nil }
        return try? storage.read(PhotoResource.self, from: storage.file(id, in: storage.assets))
    }

    private func restore(_ item: FfiWorkspaceItem, resource: PhotoResource) async {
        guard let engine = model.engine, restoring == nil else { return }
        restoring = item.id
        defer { restoring = nil }
        do {
            try await PhotoRestore.restore(item, resource: resource, engine: engine)
            restored = item.id
        } catch {
            model.message = WorkspaceModel.safeMessage(error)
        }
    }
}

private func fileSize(_ count: UInt64) -> String {
    ByteCountFormatter.string(fromByteCount: Int64(clamping: count), countStyle: .file)
}
