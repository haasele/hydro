from sqlalchemy import Column, ForeignKey, Integer, String, create_engine, select
from sqlalchemy.orm import DeclarativeBase, Session, relationship


class Base(DeclarativeBase):
    pass


class Team(Base):
    __tablename__ = "teams"

    id = Column(Integer, primary_key=True)
    name = Column(String, nullable=False)
    members = relationship("Member", back_populates="team")


class Member(Base):
    __tablename__ = "members"

    id = Column(Integer, primary_key=True)
    name = Column(String, nullable=False)
    team_id = Column(ForeignKey("teams.id"))
    team = relationship("Team", back_populates="members")


engine = create_engine("sqlite://")
Base.metadata.create_all(engine)
with Session(engine) as session:
    team = Team(name="hydro", members=[Member(name="ada"), Member(name="grace")])
    session.add(team)
    session.commit()
    print("teams", [row.name for row in session.scalars(select(Team).order_by(Team.id))])
    members = session.scalars(select(Member).order_by(Member.name)).all()
    print("members", [(member.name, member.team.name) for member in members])
    print("count", session.query(Member).count())
