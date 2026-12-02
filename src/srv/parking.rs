// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
use std::collections::HashSet;
use std::pin::Pin;
use tokio_stream::Stream;
use tonic::{async_trait, Request, Response, Status};
use crate::cluster::EtcdNode;
use crate::etcdpb::etcdserverpb::{ Member, MemberAddRequest, MemberAddResponse, MemberListRequest, MemberListResponse, MemberPromoteRequest, MemberPromoteResponse, MemberRemoveRequest, MemberRemoveResponse, MemberUpdateRequest, MemberUpdateResponse};
use crate::etcdpb::etcdserverpb::cluster_server::Cluster;
use crate::etcdpb::v3electionpb::{CampaignRequest, CampaignResponse, LeaderRequest, LeaderResponse, ProclaimRequest, ProclaimResponse, ResignRequest, ResignResponse};
use crate::etcdpb::v3electionpb::election_server::Election;
use crate::peer::PeerState;

/// [join] An announcing node not answering yet is dialled again this often, so many times (30 s)
const JOIN_RETRY_EVERY: std::time::Duration = std::time::Duration::from_millis(500);
const JOIN_RETRIES: usize = 60;

/// what an API etcds does not implement answers, with its code
fn unimplemented() -> Status {
    Status::unimplemented(tr!("srv.unimplemented"))
}

// [coord] Lock: srv/lock.rs

type ObserveResult<T> = Result<Response<T>, Status>;

type ObserveResponseStream = Pin<Box<dyn Stream<Item = Result<LeaderResponse, Status>> + Send>>;

#[async_trait]
impl Election for EtcdNode {
    async fn campaign(&self, _request: Request<CampaignRequest>) -> Result<Response<CampaignResponse>, Status> {
        Err(unimplemented())
    }

    async fn proclaim(&self, _request: Request<ProclaimRequest>) -> Result<Response<ProclaimResponse>, Status> {
        Err(unimplemented())
    }

    async fn leader(&self, _request: Request<LeaderRequest>) -> Result<Response<LeaderResponse>, Status> {
        Err(unimplemented())
    }

    type ObserveStream = ObserveResponseStream;

    async fn observe(&self, _request: Request<LeaderRequest>) -> ObserveResult<ObserveResponseStream> {
        Err(unimplemented())
    }

    async fn resign(&self, _request: Request<ResignRequest>) -> Result<Response<ResignResponse>, Status> {
        Err(unimplemented())
    }
    //
}
// [auth] Auth: srv/auth.rs

#[async_trait]
impl Cluster for EtcdNode {
    async fn member_add(&self, request: Request<MemberAddRequest>) -> Result<Response<MemberAddResponse>, Status> {
        // [auth] a node announcing itself is a peer, with the cluster's token
        self.check_root(request.metadata()).await?;
        let ma = request.into_inner();
        let peers: HashSet<&str> = HashSet::from_iter(ma.peer_ur_ls.iter().map(|p| p.as_str()));
        // [lockup] dialled with the peer lock released - it dials back the caller
        self.add_peers(peers.clone()).await;
        // [failover] one held, and Spare, that announces itself again has restarted: back
        self.peers.read().await.back(&peers, &self.log).await;
        // [join] A node announces itself as it starts (init), before it serves: the dial back
        // above can find nothing there yet. Not held, it would never be written to - the
        // cluster's first node, which learns of the others from their announce alone, kept
        // every key to itself. Dialled again, a while, until it answers.
        let missing = self.peers.read().await.not_held(peers).await;
        if !missing.is_empty() {
            let node = self.clone();
            tokio::spawn(async move {
                for _ in 0..JOIN_RETRIES {
                    tokio::time::sleep(JOIN_RETRY_EVERY).await;
                    let want: HashSet<&str> = missing.iter().map(|u| u.as_str()).collect();
                    if node.add_peers(want.clone()).await > 0 {
                        // [q-registry] as below: the peer now held gets this node's registry
                        node.peers.read().await.joined().notify_one();
                    }
                    if node.peers.read().await.not_held(want).await.is_empty() {
                        break;
                    }
                }
            });
        }
        // [q-registry] A node announcing itself has just started, or just
        // connected: of this node's queue registry it holds nothing, or what a
        // restart left of it. Write it again - also when the caller is a peer
        // held already, which `add_peers` does not count as one joining.
        self.peers.read().await.joined().notify_one();
        Ok(Response::new(MemberAddResponse::default()))
    }

    async fn member_remove(&self, _request: Request<MemberRemoveRequest>) -> Result<Response<MemberRemoveResponse>, Status> {
        Err(unimplemented())
    }

    async fn member_update(&self, _request: Request<MemberUpdateRequest>) -> Result<Response<MemberUpdateResponse>, Status> {
        Err(unimplemented())
    }

    async fn member_list(&self, request: Request<MemberListRequest>) -> Result<Response<MemberListResponse>, Status> {
        self.check_call(request.metadata(), None).await?;
        let peers = self.peers.read().await;
        let peer_info = peers.peer_info().await;
        let members: Vec<Member> = peer_info.into_iter().map(|(id, conn, state)| {
            Member {
                id,
                name: String::new(),
                peer_ur_ls: vec![conn],
                client_ur_ls: vec![],
                is_learner: state != PeerState::Online,
            }
        }).collect();
        Ok(Response::new(MemberListResponse {
            header: Some(self.response_header()),
            members,
        }))
    }

    async fn member_promote(&self, request: Request<MemberPromoteRequest>) -> Result<Response<MemberPromoteResponse>, Status> {
        self.check_root(request.metadata()).await?;
        let peer_id = request.into_inner().id;
        let peers = self.peers.read().await;
        let current = peers.peer_state(peer_id).await;
        // [q-registry] Promoted, the peer gets this node's whole current part of
        // the queue registry: its registrations written again (a join), and what
        // the peer still places on this node that it no longer holds withdrawn
        // there - however long it was Spare, it misses nothing of this node's.
        let caught_up = |p: Option<crate::cluster::EtcdPeerNodeType>| {
            if let Some(p) = p {
                let node = self.clone();
                tokio::spawn(async move { node.withdraw_stale_at(p).await; });
            }
        };
        match current {
            None => Err(Status::not_found(tr!("srv.no_peer", id = peer_id))),
            Some(PeerState::Spare) => {
                peers.promote_to_syncing(peer_id, &self.log).await;
                caught_up(peers.handle(peer_id).await);
                Ok(Response::new(MemberPromoteResponse::default()))
            }
            Some(PeerState::InProgress) => {
                peers.promote_to_online(peer_id, &self.log).await;
                caught_up(peers.handle(peer_id).await);
                Ok(Response::new(MemberPromoteResponse::default()))
            }
            Some(PeerState::Online) => {
                Err(Status::failed_precondition(tr!("srv.already_online")))
            }
        }
    }
}