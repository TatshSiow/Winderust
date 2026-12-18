//! Bounded IP Helper enumeration and read-only TCP payload queries.
use crate::runtime::observations::tcp_activity::NetworkActivityCounters;
use std::{
    collections::BTreeSet,
    ffi::c_void,
    mem,
    ptr::{self, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetPerTcp6ConnectionEStats, GetPerTcpConnectionEStats,
        TCP_ESTATS_DATA_ROD_v0, TCP_ESTATS_DATA_RW_v0, TcpConnectionEstatsData, MIB_TCP6ROW,
        MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_LH, MIB_TCPROW_LH_0,
        MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::{AF_INET, AF_INET6, IN6_ADDR, IN6_ADDR_0},
};

const MAX_TCP_TABLE_BYTES: u32 = 16 * 1024 * 1024;
const TCP_STATE_SYN_SENT: u32 = 3;
const TCP_STATE_SYN_RECEIVED: u32 = 4;
const TCP_STATE_ESTABLISHED: u32 = 5;

/// Only rows selected from the current owner-PID table reach the statistics adapter.
pub(crate) struct TcpConnection(pub(super) TcpRow);

pub(super) enum TcpRow {
    V4(MIB_TCPROW_LH),
    V6(MIB_TCP6ROW),
}

impl TcpConnection {
    pub(crate) fn counters(&self) -> Option<NetworkActivityCounters> {
        match &self.0 {
            TcpRow::V4(row) => tcp4_data_stats(row),
            TcpRow::V6(row) => tcp6_data_stats(row),
        }
    }
}

/// Visit rows while their family table is live. Do not retain a second row inventory.
pub(crate) fn visit_target_connections(
    target_ids: &BTreeSet<u32>,
    mut visit: impl FnMut(u32, String, &TcpConnection),
) -> Result<(), String> {
    for address_family in [AF_INET as u32, AF_INET6 as u32] {
        let buffer = query_ip_helper_table(|table, size| {
            // SAFETY: query_ip_helper_table passes either a null sizing buffer or aligned writable
            // storage of the byte count in size; address_family and table class are documented.
            unsafe {
                GetExtendedTcpTable(
                    table,
                    size,
                    0,
                    address_family,
                    TCP_TABLE_OWNER_PID_CONNECTIONS,
                    0,
                )
            }
        })?;

        if address_family == AF_INET as u32 {
            for row in table_rows::<MIB_TCPROW_OWNER_PID>(buffer.as_bytes())? {
                if target_ids.contains(&row.dwOwningPid) {
                    let Some(connection) = tcp4_connection_key(&row) else {
                        continue;
                    };
                    visit(row.dwOwningPid, connection, &tcp4_connection(&row));
                }
            }
        } else {
            for row in table_rows::<MIB_TCP6ROW_OWNER_PID>(buffer.as_bytes())? {
                if target_ids.contains(&row.dwOwningPid) {
                    let Some(connection) = tcp6_connection_key(&row) else {
                        continue;
                    };
                    visit(row.dwOwningPid, connection, &tcp6_connection(&row));
                }
            }
        }
    }
    Ok(())
}

fn tcp4_connection_key(row: &MIB_TCPROW_OWNER_PID) -> Option<String> {
    is_monitored_tcp_state(row.dwState).then(|| {
        format!(
            "tcp4:{}:{}:{}:{}",
            row.dwLocalAddr, row.dwLocalPort, row.dwRemoteAddr, row.dwRemotePort
        )
    })
}

fn tcp6_connection_key(row: &MIB_TCP6ROW_OWNER_PID) -> Option<String> {
    is_monitored_tcp_state(row.dwState).then(|| {
        format!(
            "tcp6:{:?}:{}:{:?}:{}:{}:{}",
            row.ucLocalAddr,
            row.dwLocalScopeId,
            row.ucRemoteAddr,
            row.dwRemoteScopeId,
            row.dwLocalPort,
            row.dwRemotePort
        )
    })
}

fn tcp4_connection(row: &MIB_TCPROW_OWNER_PID) -> TcpConnection {
    let tcp_row = MIB_TCPROW_LH {
        Anonymous: MIB_TCPROW_LH_0 {
            dwState: row.dwState,
        },
        dwLocalAddr: row.dwLocalAddr,
        dwLocalPort: row.dwLocalPort,
        dwRemoteAddr: row.dwRemoteAddr,
        dwRemotePort: row.dwRemotePort,
    };
    TcpConnection(TcpRow::V4(tcp_row))
}

fn tcp6_connection(row: &MIB_TCP6ROW_OWNER_PID) -> TcpConnection {
    let tcp_row = MIB_TCP6ROW {
        State: row.dwState as i32,
        LocalAddr: IN6_ADDR {
            u: IN6_ADDR_0 {
                Byte: row.ucLocalAddr,
            },
        },
        dwLocalScopeId: row.dwLocalScopeId,
        dwLocalPort: row.dwLocalPort,
        RemoteAddr: IN6_ADDR {
            u: IN6_ADDR_0 {
                Byte: row.ucRemoteAddr,
            },
        },
        dwRemoteScopeId: row.dwRemoteScopeId,
        dwRemotePort: row.dwRemotePort,
    };
    TcpConnection(TcpRow::V6(tcp_row))
}

fn read_tcp_data_stats(
    read: impl FnOnce(&mut TCP_ESTATS_DATA_RW_v0, &mut TCP_ESTATS_DATA_ROD_v0) -> u32,
) -> Option<NetworkActivityCounters> {
    let mut rw = TCP_ESTATS_DATA_RW_v0 {
        EnableCollection: 0,
    };
    let mut rod = TCP_ESTATS_DATA_ROD_v0::default();
    // Windows can report success with undefined counters when collection is disabled.
    if read(&mut rw, &mut rod) != NO_ERROR || rw.EnableCollection == 0 {
        return None;
    }
    Some(NetworkActivityCounters {
        bytes_in: rod.DataBytesIn,
        bytes_out: rod.DataBytesOut,
    })
}

fn tcp4_data_stats(row: &MIB_TCPROW_LH) -> Option<NetworkActivityCounters> {
    read_tcp_data_stats(|rw, rod| {
        // SAFETY: row is initialized, the writable buffers match the version-zero data
        // structures and supplied sizes, and the unused static-data buffer is null.
        unsafe {
            GetPerTcpConnectionEStats(
                row,
                TcpConnectionEstatsData,
                ptr::from_mut(rw).cast(),
                0,
                mem::size_of::<TCP_ESTATS_DATA_RW_v0>() as u32,
                null_mut(),
                0,
                0,
                ptr::from_mut(rod).cast(),
                0,
                mem::size_of::<TCP_ESTATS_DATA_ROD_v0>() as u32,
            )
        }
    })
}

fn tcp6_data_stats(row: &MIB_TCP6ROW) -> Option<NetworkActivityCounters> {
    read_tcp_data_stats(|rw, rod| {
        // SAFETY: row is initialized, the writable buffers match the version-zero data
        // structures and supplied sizes, and the unused static-data buffer is null.
        unsafe {
            GetPerTcp6ConnectionEStats(
                row,
                TcpConnectionEstatsData,
                ptr::from_mut(rw).cast(),
                0,
                mem::size_of::<TCP_ESTATS_DATA_RW_v0>() as u32,
                null_mut(),
                0,
                0,
                ptr::from_mut(rod).cast(),
                0,
                mem::size_of::<TCP_ESTATS_DATA_ROD_v0>() as u32,
            )
        }
    })
}

fn is_monitored_tcp_state(state: u32) -> bool {
    matches!(
        state,
        TCP_STATE_SYN_SENT | TCP_STATE_SYN_RECEIVED | TCP_STATE_ESTABLISHED
    )
}

#[derive(Default)]
struct TcpTable {
    words: Vec<u32>,
    bytes: usize,
}

impl TcpTable {
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: bytes is at most the number of initialized bytes in words.
        unsafe { std::slice::from_raw_parts(self.words.as_ptr().cast(), self.bytes) }
    }
}

fn query_ip_helper_table(
    mut query: impl FnMut(*mut c_void, *mut u32) -> u32,
) -> Result<TcpTable, String> {
    const _: () = {
        assert!(mem::align_of::<u32>() >= mem::align_of::<MIB_TCPTABLE_OWNER_PID>());
        assert!(mem::align_of::<u32>() >= mem::align_of::<MIB_TCP6TABLE_OWNER_PID>());
    };
    let mut size = 0;
    let first_status = query(null_mut(), &mut size);
    if first_status != ERROR_INSUFFICIENT_BUFFER && first_status != NO_ERROR {
        return Err(format!(
            "TCP activity detection failed to size IP Helper table with error {first_status}."
        ));
    }

    let mut table = TcpTable::default();
    if size == 0 {
        return Ok(table);
    }

    for _ in 0..4 {
        if size > MAX_TCP_TABLE_BYTES {
            return Err("IP Helper TCP table exceeded the supported size.".into());
        }
        let capacity = size;
        let words = (capacity as usize).div_ceil(mem::size_of::<u32>());
        table
            .words
            .try_reserve_exact(words - table.words.len())
            .map_err(|error| format!("Could not allocate the IP Helper TCP table: {error}"))?;
        table.words.resize(words, 0);
        let status = query(table.words.as_mut_ptr().cast(), &mut size);
        if status == NO_ERROR {
            if size > capacity {
                return Err("IP Helper returned an invalid TCP table size.".into());
            }
            table.bytes = size as usize;
            return Ok(table);
        }
        if status != ERROR_INSUFFICIENT_BUFFER || size <= capacity {
            return Err(format!(
                "TCP activity detection failed to read IP Helper table with error {status}."
            ));
        }
    }
    Err("The IP Helper TCP table kept growing during capture.".into())
}

/// An IP Helper owner PID table row with its SDK table offset.
///
/// # Safety
/// The row must have a nonzero size and accept every initialized byte pattern.
unsafe trait TcpOwnerRow: Copy + 'static {
    const TABLE_OFFSET: usize;
}

// SAFETY: All six fields are u32 and the offset comes from the SDK's IPv4 table layout.
unsafe impl TcpOwnerRow for MIB_TCPROW_OWNER_PID {
    const TABLE_OFFSET: usize = mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
}

// SAFETY: The two addresses are byte arrays, all other fields are u32, and the offset comes
// from the SDK's IPv6 table layout.
unsafe impl TcpOwnerRow for MIB_TCP6ROW_OWNER_PID {
    const TABLE_OFFSET: usize = mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
}

fn table_rows<T: TcpOwnerRow>(buffer: &[u8]) -> Result<impl Iterator<Item = T> + '_, &'static str> {
    const INVALID_TABLE: &str = "IP Helper returned an incomplete TCP table.";
    let count = if buffer.is_empty() {
        0
    } else {
        u32::from_ne_bytes(*buffer.first_chunk().ok_or(INVALID_TABLE)?) as usize
    };
    let row_size = mem::size_of::<T>();
    let rows = if count == 0 {
        &[]
    } else {
        let end = count
            .checked_mul(row_size)
            .and_then(|len| T::TABLE_OFFSET.checked_add(len))
            .ok_or(INVALID_TABLE)?;
        buffer.get(T::TABLE_OFFSET..end).ok_or(INVALID_TABLE)?
    };
    Ok(rows.chunks_exact(row_size).map(|row| {
        // SAFETY: each chunk contains one full row. TcpOwnerRow admits all byte patterns.
        unsafe { row.as_ptr().cast::<T>().read_unaligned() }
    }))
}

#[cfg(test)]
mod tests;
