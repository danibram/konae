import Foundation
import Virtualization
import Darwin

let args = CommandLine.arguments
let config = VZVirtualMachineConfiguration()
let boot = VZLinuxBootLoader(kernelURL: URL(fileURLWithPath: args[1]))
boot.initialRamdiskURL = URL(fileURLWithPath: args[2])
boot.commandLine = "console=hvc0 panic=0 loglevel=5 konae_step=\(args[4])"
config.bootLoader = boot
config.cpuCount = 3
config.memorySize = 1536 * 1024 * 1024
config.storageDevices = try ([args[3]] + Array(args.dropFirst(6))).map { path in
    let disk = try VZDiskImageStorageDeviceAttachment(url: URL(fileURLWithPath: path), readOnly: false,
                                                     cachingMode: .uncached, synchronizationMode: .full)
    return VZVirtioBlockDeviceConfiguration(attachment: disk)
}
config.entropyDevices = [VZVirtioEntropyDeviceConfiguration()]
config.socketDevices = [VZVirtioSocketDeviceConfiguration()]
let serial = VZVirtioConsoleDeviceSerialPortConfiguration()
serial.attachment = VZFileHandleSerialPortAttachment(fileHandleForReading: nil, fileHandleForWriting: .standardOutput)
config.serialPorts = [serial]
try config.validate()
let vm = VZVirtualMachine(configuration: config)
signal(SIGPIPE, SIG_IGN)

func relay(_ source: Int32, _ target: Int32) {
    var bytes = [UInt8](repeating: 0, count: 65536)
    while true {
        let n = read(source, &bytes, bytes.count)
        if n <= 0 { break }
        var offset = 0
        while offset < n {
            let sent = bytes.withUnsafeBytes { write(target, $0.baseAddress! + offset, n - offset) }
            if sent <= 0 { return }
            offset += sent
        }
    }
    shutdown(target, SHUT_WR)
}

func bridge(_ socket: VZVirtioSocketDevice, _ client: Int32) {
    socket.connect(toPort: 9000) { result in
        guard case .success(let connection) = result else { close(client); return }
        let peer = connection.fileDescriptor
        let group = DispatchGroup()
        DispatchQueue.global().async(group: group) { relay(client, peer) }
        DispatchQueue.global().async(group: group) { relay(peer, client) }
        group.notify(queue: .main) { close(client); connection.close() }
    }
}

let fd = Int32(args[5])!
let incoming = DispatchSource.makeReadSource(fileDescriptor: fd, queue: .main)
let stop = DispatchSource.makeReadSource(fileDescriptor: STDIN_FILENO, queue: .main)
vm.start { result in
    if case .failure(let error) = result { fatalError(error.localizedDescription) }
    let socket = vm.socketDevices[0] as! VZVirtioSocketDevice
    incoming.setEventHandler {
        let client = accept(fd, nil, nil)
        if client >= 0 { bridge(socket, client) }
    }
    incoming.resume()
    stop.setEventHandler {
        stop.cancel()
        vm.stop { error in
            if let error = error { fatalError(error.localizedDescription) }
            exit(0)
        }
    }
    stop.resume()
}
dispatchMain()
