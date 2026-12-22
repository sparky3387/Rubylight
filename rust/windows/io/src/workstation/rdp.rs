//! Check the local Windows RDP service before opening the child desktop ActiveX control.
//! The client uses the default loopback port. A different port or unknown owner is a refusal.

use anyhow::{Context, Result, bail, ensure};
use std::mem::{offset_of, size_of};
use windows::{
    Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR, WIN32_ERROR},
        NetworkManagement::IpHelper::*,
        Networking::WinSock::{AF_INET, AF_INET6},
        System::{Registry::*, Services::*},
    },
    core::{Owned, PCWSTR, w},
};

const PORT: u16 = 3389;

fn setting(key: PCWSTR, name: PCWSTR) -> Result<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: Both strings are static and the buffer is the size of one DWORD.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
        .ok()?;
    }
    Ok(value)
}

fn service_pid() -> Result<u32> {
    // SAFETY: Owned closes each fresh service handle. The buffer has the alignment and
    // size of SERVICE_STATUS_PROCESS and its mutable borrow ends before it is read.
    unsafe {
        let manager = Owned::new(OpenSCManagerW(
            PCWSTR::null(),
            PCWSTR::null(),
            SC_MANAGER_CONNECT,
        )?);
        let service = Owned::new(OpenServiceW(
            *manager,
            w!("TermService"),
            SERVICE_QUERY_STATUS,
        )?);
        let mut status = SERVICE_STATUS_PROCESS::default();
        let data = std::slice::from_raw_parts_mut(
            (&raw mut status).cast::<u8>(),
            size_of::<SERVICE_STATUS_PROCESS>(),
        );
        QueryServiceStatusEx(*service, SC_STATUS_PROCESS_INFO, Some(data), &mut 0)?;
        ensure!(
            status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0,
            "Windows Remote Desktop Services is not running"
        );
        Ok(status.dwProcessId)
    }
}

/// Read the DWORD count and an array of owner-PID rows. Only the four explicitly
/// paired table and row types below are used. They contain only integers.
fn table(udp: bool, v6: bool) -> Result<Vec<u32>> {
    let family = u32::from(if v6 { AF_INET6 } else { AF_INET }.0);
    let mut storage = Vec::<u32>::new();
    for _ in 0..4 {
        let mut bytes = (storage.len() * size_of::<u32>()) as u32;
        let buffer = (!storage.is_empty()).then(|| storage.as_mut_ptr().cast());
        // SAFETY: Windows receives a null buffer for the size query, then a DWORD-aligned
        // allocation of exactly the reported capacity. The tables contain no pointers.
        let result = unsafe {
            if udp {
                GetExtendedUdpTable(buffer, &mut bytes, false, family, UDP_TABLE_OWNER_PID, 0)
            } else {
                GetExtendedTcpTable(
                    buffer,
                    &mut bytes,
                    false,
                    family,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            }
        };
        if result == ERROR_INSUFFICIENT_BUFFER.0 {
            ensure!(bytes <= 64 << 20, "Windows IP table too large");
            storage.resize((bytes as usize).div_ceil(4), 0);
            continue;
        }
        if result != NO_ERROR.0 {
            WIN32_ERROR(result).ok()?;
        }
        ensure!(
            bytes >= 4 && bytes as usize <= storage.len() * 4,
            "incomplete Windows IP table"
        );
        storage.truncate(bytes as usize / 4);
        return Ok(storage);
    }
    bail!("Windows IP table changed during the check")
}

fn inspect(
    data: &[u32],
    stride: usize,
    port: usize,
    owner: usize,
    address: Option<usize>,
    pid: u32,
) -> Result<bool> {
    let (&count, rows) = data
        .split_first()
        .context("missing Windows IP table header")?;
    ensure!(
        (count as usize) <= rows.len() / stride,
        "truncated Windows IP table"
    );
    let mut available = false;
    for row in rows.chunks_exact(stride).take(count as usize) {
        if u16::from_be(row[port] as u16) != PORT {
            continue;
        }
        ensure!(
            row[owner] == pid,
            "another process owns a Remote Desktop port"
        );
        if let Some(i) = address {
            let addr = std::net::Ipv4Addr::from(row[i].to_ne_bytes());
            available |= addr.is_unspecified() || addr == std::net::Ipv4Addr::LOCALHOST;
        }
    }
    Ok(available)
}

/// Require NLA and a loopback listener owned by the Windows Remote Desktop service.
pub fn check() -> Result<()> {
    ensure!(
        setting(
            w!(r"SYSTEM\CurrentControlSet\Control\Terminal Server"),
            w!("fDenyTSConnections")
        )? == 0,
        "Remote Desktop is disabled"
    );
    let key = w!(r"SYSTEM\CurrentControlSet\Control\Terminal Server\WinStations\RDP-Tcp");
    ensure!(
        setting(key, w!("PortNumber"))? == u32::from(PORT),
        "the child desktop requires the standard Remote Desktop port"
    );
    ensure!(
        setting(key, w!("UserAuthentication"))? == 1,
        "network level authentication is required"
    );
    let pid = service_pid()?;
    macro_rules! check_table {
        ($udp:expr, $v6:expr, $row:ty, $address:expr) => {
            inspect(
                &table($udp, $v6)?,
                size_of::<$row>() / 4,
                offset_of!($row, dwLocalPort) / 4,
                offset_of!($row, dwOwningPid) / 4,
                $address,
                pid,
            )?
        };
    }
    let local = check_table!(
        false,
        false,
        MIB_TCPROW_OWNER_PID,
        Some(offset_of!(MIB_TCPROW_OWNER_PID, dwLocalAddr) / 4)
    );
    check_table!(false, true, MIB_TCP6ROW_OWNER_PID, None);
    check_table!(true, false, MIB_UDPROW_OWNER_PID, None);
    check_table!(true, true, MIB_UDP6ROW_OWNER_PID, None);
    ensure!(
        local && service_pid()? == pid,
        "Windows Remote Desktop does not own the loopback listener"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_complete_table_with_exclusive_service_ownership_passes() {
        let port = u32::from(PORT.to_be());
        let addr = u32::from_ne_bytes([127, 0, 0, 1]);
        let valid = [1, addr, port, 10];
        assert!(inspect(&valid, 3, 1, 2, Some(0), 10).unwrap());
        assert!(!inspect(&valid, 3, 1, 2, None, 10).unwrap());
        assert!(inspect(&valid[..3], 3, 1, 2, Some(0), 10).is_err());
        assert!(inspect(&[2, 0, port, 10, addr, port, 11], 3, 1, 2, Some(0), 10).is_err());
    }
}
