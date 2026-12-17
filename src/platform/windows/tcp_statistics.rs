//! Sole owner of TCP data counter enrollment. The subsequent read verifies that
//! collection is enabled, including when a connection was already enrolled.
use super::tcp_activity::{TcpConnection, TcpRow};
use std::{mem, ptr};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    SetPerTcp6ConnectionEStats, SetPerTcpConnectionEStats, TCP_ESTATS_DATA_RW_v0,
    TcpConnectionEstatsData, MIB_TCP6ROW, MIB_TCPROW_LH,
};

pub(crate) fn enable_collection(connection: &TcpConnection) {
    match &connection.0 {
        TcpRow::V4(row) => enable_tcp4_data_stats(row),
        TcpRow::V6(row) => enable_tcp6_data_stats(row),
    }
}

fn enable_tcp4_data_stats(row: &MIB_TCPROW_LH) {
    let rw = TCP_ESTATS_DATA_RW_v0 {
        EnableCollection: 1,
    };
    // SAFETY: row and rw are fully initialized for the synchronous call and the supplied size
    // matches TCP_ESTATS_DATA_RW_v0.
    unsafe {
        SetPerTcpConnectionEStats(
            row,
            TcpConnectionEstatsData,
            ptr::from_ref(&rw).cast(),
            0,
            mem::size_of::<TCP_ESTATS_DATA_RW_v0>() as u32,
            0,
        );
    }
}

fn enable_tcp6_data_stats(row: &MIB_TCP6ROW) {
    let rw = TCP_ESTATS_DATA_RW_v0 {
        EnableCollection: 1,
    };
    // SAFETY: row and rw are fully initialized for the synchronous call and the supplied size
    // matches TCP_ESTATS_DATA_RW_v0.
    unsafe {
        SetPerTcp6ConnectionEStats(
            row,
            TcpConnectionEstatsData,
            ptr::from_ref(&rw).cast(),
            0,
            mem::size_of::<TCP_ESTATS_DATA_RW_v0>() as u32,
            0,
        );
    }
}
